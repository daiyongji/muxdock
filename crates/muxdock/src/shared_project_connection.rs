//! Shared-project transport, capability persistence and native terminal attachments.

use base64::{Engine as _, engine::general_purpose::STANDARD};
use muxdock_core::MutexExt;
use muxdock_platform::SecretStore;
use muxdock_project_client::{
    ClientConnection, ClientHandle, ClientOptions, TerminalReply, TerminalResponse,
    TerminalTraffic, connect_endpoint,
};
use muxdock_project_proto::{
    api::{
        ApiError, ApiResult, Command, ErrorCode, Event, ParticipantDto, ParticipantRole,
        ProjectDto, SessionDto, SessionStatus,
    },
    crypto::{KeyPair, host_id},
    invite::ProjectInvite,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    io::{self, Write},
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::Notify;
use zeroize::{Zeroize, Zeroizing};

use crate::session::TerminalRuntime;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RecentProject {
    pub project_id: String,
    pub broker_url: String,
    pub host_public_key: String,
    pub label: String,
    pub credential_key: String,
}

#[derive(Serialize, Deserialize)]
struct Credentials {
    device_secret: String,
    participant_secret: String,
    nickname: String,
}
impl Drop for Credentials {
    fn drop(&mut self) {
        self.device_secret.zeroize();
        self.participant_secret.zeroize();
    }
}

#[derive(Clone, Default)]
pub struct ProjectSnapshot {
    pub online: bool,
    pub connection_id: Option<String>,
    pub participant: Option<ParticipantDto>,
    pub project: Option<ProjectDto>,
    pub sessions: Vec<SessionDto>,
    pub participants: Vec<ParticipantDto>,
    pub requests: Vec<(String, String)>,
    /// A project-level failure (a broken event stream, a rejected
    /// credential). While online it marks the tab title 出错. A refused or
    /// unconfirmed keystroke or resize goes to `terminal_errors` instead
    /// (ADR-0263).
    pub error: Option<String>,
    /// Offline and still retrying on its own. False while online, and after
    /// the Host rejected the saved credential (ADR-0230).
    pub reconnecting: bool,
    /// Largest file the Host accepts, from its last authentication; 0 for a
    /// Host without uploads (ADR-0242).
    pub upload_max_bytes: u64,
    /// The Host answers transcript requests, from its last authentication
    /// (ADR-0287).
    pub transcript_read: bool,
    /// The last refused or unconfirmed keystroke or resize of each tab, by
    /// `attachment_key`. Only that tab's footer shows it, and only for
    /// `TERMINAL_ERROR_SHOWN_FOR` (ADR-0263).
    pub terminal_errors: HashMap<String, TerminalError>,
}

/// A keystroke or resize the Host refused or never confirmed (ADR-0263).
#[derive(Clone, Debug)]
pub struct TerminalError {
    message: String,
    /// Place in this connection's send order; a later confirmed operation
    /// clears it, an earlier one does not.
    sequence: u64,
    at: Instant,
}

pub struct ProjectConnection {
    pub recent: RecentProject,
    state: Mutex<ProjectSnapshot>,
    handle: Mutex<Option<ClientHandle>>,
    attachments: Mutex<HashMap<String, Weak<Attachment>>>,
    executor: tokio::runtime::Handle,
    retry: Notify,
    /// The last control reclaim sent for each tab, as (connection, control
    /// generation), so a catalog change does not resend the same request.
    reclaims: Mutex<HashMap<String, (String, u64)>>,
    /// Numbers keystrokes and resizes in send order (ADR-0263).
    sent_operations: AtomicU64,
    /// Sessions a tab is resuming or reopening right now, so a second Enter
    /// sends nothing and the tab footer says it is under way (ADR-0278).
    reviving: Mutex<std::collections::HashSet<String>>,
}

impl std::fmt::Debug for ProjectConnection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProjectConnection")
            .field("project_id", &self.recent.project_id)
            .finish_non_exhaustive()
    }
}

pub struct Attachment {
    pub session_id: String,
    pub run_id: String,
    runtime: Mutex<Option<Arc<TerminalRuntime>>>,
    sequence: Mutex<u64>,
    sync: Mutex<ScreenSync>,
    closed: AtomicBool,
    changed: Notify,
    /// Sizes this tab asks the Host for, one at a time (ADR-0295).
    resizes: Mutex<ResizeQueue>,
    motion: Mutex<MotionQueue>,
}

/// Mouse positions are replaceable only within one run, connection and
/// control generation. The attachment itself identifies the run.
#[derive(Clone, PartialEq, Eq)]
struct InputLease {
    connection: String,
    generation: u64,
}

#[derive(Default)]
struct MotionQueue {
    active: Option<InputLease>,
    latest: Option<Vec<u8>>,
}

impl MotionQueue {
    fn offer(&mut self, lease: &InputLease, bytes: &[u8]) -> bool {
        if self.active.as_ref() == Some(lease) {
            self.latest = Some(bytes.to_vec());
            return false;
        }
        self.active = Some(lease.clone());
        self.latest = None;
        true
    }

    fn finish(&mut self, lease: &InputLease, confirmed: bool) -> Option<Vec<u8>> {
        if self.active.as_ref() != Some(lease) {
            return None;
        }
        let next = self.latest.take().filter(|_| confirmed);
        if next.is_none() {
            self.active = None;
        }
        next
    }
}

/// The project socket can be online before a specific tab has a usable
/// screen. Input is safe only after the exact run's bootstrap (ADR-0302).
#[derive(Debug, PartialEq, Eq)]
enum ScreenSync {
    Waiting,
    Requesting(String),
    Failed(String),
    Ready,
}

impl Attachment {
    fn ready(&self) -> bool {
        *self.sync.lock_or_recover() == ScreenSync::Ready
    }

    fn begin_retry(&self, connection_id: &str) -> Option<Command> {
        let mut sync = self.sync.lock_or_recover();
        if self.closed.load(Ordering::SeqCst)
            || !matches!(*sync, ScreenSync::Waiting | ScreenSync::Failed(_))
        {
            return None;
        }
        *sync = ScreenSync::Requesting(connection_id.to_owned());
        drop(sync);
        Some(Command::Attach {
            session_id: self.session_id.clone(),
            run_id: self.run_id.clone(),
        })
    }

    fn fail_retry(&self, connection_id: &str, reason: String) {
        let mut sync = self.sync.lock_or_recover();
        // A late answer cannot invalidate a restored screen or a new connection.
        if matches!(&*sync, ScreenSync::Requesting(id) if id == connection_id) {
            *sync = ScreenSync::Failed(reason);
        }
    }
}

#[derive(Clone)]
pub struct Attached {
    pub connection: Arc<ProjectConnection>,
    pub attachment: Arc<Attachment>,
    pub runtime: Arc<TerminalRuntime>,
    pub session: SessionDto,
}

impl std::fmt::Debug for Attached {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Attached")
            .field("session_id", &self.session.session_id)
            .finish_non_exhaustive()
    }
}

pub struct ProjectTerminal {
    pub connection: Arc<ProjectConnection>,
    attachment: Arc<Attachment>,
}

impl ProjectTerminal {
    pub fn new(attached: &Attached) -> Self {
        Self {
            connection: Arc::clone(&attached.connection),
            attachment: Arc::clone(&attached.attachment),
        }
    }
    pub fn session_id(&self) -> &str {
        &self.attachment.session_id
    }
    pub fn run_id(&self) -> &str {
        &self.attachment.run_id
    }
    pub fn attached_to(&self, connection: &Arc<ProjectConnection>, session: &SessionDto) -> bool {
        Arc::ptr_eq(&self.connection, connection)
            && self.session_id() == session.session_id
            && self.run_id() == session.run_id
    }
    pub fn can_input(&self) -> bool {
        self.connection.input_generation(&self.attachment).is_some()
    }

    pub fn mouse_motion(&self, bytes: &[u8]) {
        let mut queue = self.attachment.motion.lock_or_recover();
        let Some(lease) = self.connection.input_lease(&self.attachment) else {
            return;
        };
        if queue.offer(&lease, bytes) {
            self.connection
                .send_motion(&self.attachment, &mut queue, lease, bytes.to_vec());
        }
    }
    /// Short status after the tab title, so the session name stays readable;
    /// the full state is in the footer notice and the tab's hover text.
    pub fn suffix(&self) -> &'static str {
        let snapshot = self.connection.snapshot();
        let current = snapshot
            .sessions
            .iter()
            .find(|session| session.session_id == self.session_id());
        if let Some(session) = current {
            if session.run_id != self.run_id() {
                return " [共享·旧运行]";
            }
            match session.status {
                SessionStatus::Starting => return " [共享·准备中]",
                SessionStatus::Exited | SessionStatus::Archived => return " [共享·已结束]",
                SessionStatus::Interrupted => return " [共享·已中断]",
                SessionStatus::Running => {}
            }
        }
        if !snapshot.online {
            " [共享·断线]"
        } else if snapshot.error.is_some() {
            " [共享·出错]"
        } else if !self.attachment.ready() {
            if matches!(
                *self.attachment.sync.lock_or_recover(),
                ScreenSync::Failed(_)
            ) {
                " [共享·同步失败]"
            } else {
                " [共享·同步中]"
            }
        } else if self.can_input() {
            " [共享·控制]"
        } else if let (Some(session), Some(me), Some(id)) = (
            current,
            snapshot.participant.as_ref(),
            snapshot.connection_id.as_deref(),
        ) && reclaim_wanted(&me.participant_id, id, session, self.run_id())
        {
            " [共享·待取回控制]"
        } else {
            " [共享·旁观]"
        }
    }
    /// The full status line shown under the tab when something needs the
    /// user's attention; the title suffix alone is cut off (ADR-0230).
    pub fn notice(&self) -> Option<(String, muxdock_ui::FooterTone)> {
        if self.connection.reviving(self.session_id()) {
            return Some(("正在继续这个会话…".into(), muxdock_ui::FooterTone::Quiet));
        }
        let snapshot = self.connection.snapshot();
        project_notice(&snapshot, self.session_id(), self.run_id())
            .or_else(|| match &*self.attachment.sync.lock_or_recover() {
                ScreenSync::Ready => None,
                ScreenSync::Failed(reason) => Some((
                    format!("未能恢复终端画面：{reason}。按 Enter 重试，不会重启会话。"),
                    muxdock_ui::FooterTone::Error,
                )),
                ScreenSync::Waiting => Some((
                    "终端画面尚未同步，按 Enter 重试。".into(),
                    muxdock_ui::FooterTone::Warning,
                )),
                ScreenSync::Requesting(_) => Some((
                    "正在同步终端画面，暂时无法输入。".into(),
                    muxdock_ui::FooterTone::Quiet,
                )),
            })
            .or_else(|| {
                self.watching()
                    .then(|| watching_notice(&snapshot, self.session_id()))
                    .flatten()
            })
            .or_else(|| {
                terminal_notice(&snapshot, self.session_id(), self.run_id(), Instant::now())
            })
    }
    /// What an upload from this tab needs: the connection, the session it
    /// types into and the Host's size limit, or why it cannot start
    /// (ADR-0242). Uploading needs this tab's input control, because the
    /// paths are typed into the session afterwards.
    pub fn upload_access(
        &self,
    ) -> Result<
        (
            ClientHandle,
            muxdock_project_client::upload::UploadTarget,
            u64,
        ),
        &'static str,
    > {
        let snapshot = self.connection.snapshot();
        if !snapshot.online {
            return Err("共享工程已断线，暂时不能上传附件");
        }
        if snapshot.upload_max_bytes == 0 {
            return Err("这个共享工程的主机版本较旧，还不支持上传附件，请主机管理员升级 Host");
        }
        let control_generation = self
            .connection
            .input_generation(&self.attachment)
            .ok_or("你在旁观这个会话，需要先取得输入控制才能上传附件")?;
        let handle = self
            .connection
            .handle
            .lock_or_recover()
            .clone()
            .ok_or("共享工程已断线，暂时不能上传附件")?;
        Ok((
            handle,
            muxdock_project_client::upload::UploadTarget {
                session_id: self.session_id().into(),
                run_id: self.run_id().into(),
                control_generation,
            },
            snapshot.upload_max_bytes,
        ))
    }
    /// What Enter does on this tab when its run is over, or `None` while it
    /// shows the live run or the project is offline (ADR-0278).
    pub fn revive_plan(&self) -> Option<RevivePlan> {
        revive_plan(
            &self.connection.snapshot(),
            self.session_id(),
            self.run_id(),
        )
    }
    /// True while the project connection is down, so Enter means "retry".
    pub fn offline(&self) -> bool {
        !self.connection.snapshot().online
    }
    /// Online and showing the session, but this tab may not type. Keys
    /// typed here would be dropped, so the tab says why (ADR-0235).
    fn watching(&self) -> bool {
        !self.offline() && self.attachment.ready() && !self.can_input()
    }
    /// Enter and 打开 both recover this tab without replacing its run.
    pub fn retry_now(&self) {
        if self.offline() {
            self.connection.retry_connection();
            return;
        }
        if !self.attachment.ready() {
            self.connection.reattach(&self.attachment);
            return;
        }
        self.connection
            .reclaims
            .lock_or_recover()
            .remove(&attachment_key(self.session_id(), self.run_id()));
        self.connection.reclaim_lost_control();
    }
    /// Ask the Host to resize this tab's terminal to the pane's grid. The
    /// size goes out once the pane has held it for `RESIZE_SETTLE`, one
    /// resize at a time, and only the latest one waiting (ADR-0295).
    pub fn resize(&self, cols: u16, rows: u16) {
        self.queue_resize(cols, rows, true);
    }
    /// Like [`Self::resize`] without the settle wait: the first half of
    /// 重新排版's nudge, which the Agent has to see before the size returns.
    pub fn resize_now(&self, cols: u16, rows: u16) {
        self.queue_resize(cols, rows, false);
    }
    fn queue_resize(&self, cols: u16, rows: u16, settle: bool) {
        if self.connection.input_generation(&self.attachment).is_none() {
            return;
        }
        let size = (
            cols.clamp(1, muxdock_project_proto::api::TERMINAL_MAX_COLS),
            rows.clamp(1, muxdock_project_proto::api::TERMINAL_MAX_ROWS),
        );
        let start = self.attachment.resizes.lock_or_recover().want(size, settle);
        if start {
            self.connection.drive_resizes(Arc::clone(&self.attachment));
        }
    }
}

/// How long a pane holds a new size before its tab sends it (ADR-0295).
/// A window drag crosses a cell boundary on almost every pointer move.
const RESIZE_SETTLE: Duration = Duration::from_millis(150);

/// How long a keystroke or resize waits for the Host's answer.
const TERMINAL_REPLY_TIMEOUT: Duration = Duration::from_secs(30);

/// One size a tab wants the Host's terminal to have (ADR-0295).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct WantedResize {
    size: (u16, u16),
    /// Wait `RESIZE_SETTLE` before sending it.
    settle: bool,
    /// It repeats a resize the Host never answered.
    retry: bool,
}

/// How the Host answered one resize.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ResizeOutcome {
    Confirmed,
    Refused,
    /// Not sent, no answer in time, or the connection closed first.
    Unconfirmed,
}

/// The resizes of one shared-project tab (ADR-0295). Every resize makes the
/// Host's Agent redraw its screen. A window drag sent one per cell boundary,
/// so a slow link kept replaying dozens of redraws after the drag ended. A
/// tab now has at most one resize on its way and sends only its latest size.
#[derive(Debug, Default)]
struct ResizeQueue {
    /// The size to send next; a newer one replaces it.
    wanted: Option<WantedResize>,
    /// A sender task is running for the tab.
    busy: bool,
    /// The last size sent and not refused; `None` when the Host's size is
    /// unknown.
    sent: Option<(u16, u16)>,
}

impl ResizeQueue {
    /// Ask for `size`. True when no sender is running, so the caller starts
    /// one.
    fn want(&mut self, size: (u16, u16), settle: bool) -> bool {
        self.wanted = Some(WantedResize {
            size,
            settle,
            retry: false,
        });
        !std::mem::replace(&mut self.busy, true)
    }

    /// Whether the sender waits `RESIZE_SETTLE` before taking the next size.
    fn settles(&self) -> bool {
        self.wanted.is_some_and(|wanted| wanted.settle)
    }

    /// Take the next size to send, given the size of the tab's copy of the
    /// Host screen. A size the screen already has is skipped unless another
    /// was sent since, which may still be on its way: 重新排版's nudge sends
    /// one column less and then the size the screen still shows. `None`
    /// ends the sender.
    fn next(&mut self, shown: Option<(u16, u16)>) -> Option<WantedResize> {
        match self.wanted.take() {
            Some(wanted)
                if shown != Some(wanted.size)
                    || self.sent.is_some_and(|sent| sent != wanted.size) =>
            {
                self.sent = Some(wanted.size);
                Some(wanted)
            }
            _ => {
                self.busy = false;
                None
            }
        }
    }

    /// Record the Host's answer to `sent`. True when the tab's footer should
    /// report the failure. A resize is safe to repeat, so one the Host never
    /// answered is sent once more unless a newer size is already waiting.
    fn finished(&mut self, sent: WantedResize, outcome: ResizeOutcome) -> bool {
        match outcome {
            ResizeOutcome::Confirmed => false,
            ResizeOutcome::Refused => {
                self.sent = None;
                true
            }
            ResizeOutcome::Unconfirmed => {
                self.sent = None;
                if sent.retry {
                    return true;
                }
                if self.wanted.is_none() {
                    self.wanted = Some(WantedResize {
                        size: sent.size,
                        settle: false,
                        retry: true,
                    });
                }
                false
            }
        }
    }

    /// Drop what is waiting and end the sender: the tab lost control, closed
    /// or went offline.
    fn stop(&mut self) {
        self.wanted = None;
        self.busy = false;
    }
}

/// Status line for a shared-project tab showing `run_id` of `session_id`, or
/// `None` when it is connected and running normally.
fn project_notice(
    snapshot: &ProjectSnapshot,
    session_id: &str,
    run_id: &str,
) -> Option<(String, muxdock_ui::FooterTone)> {
    use muxdock_ui::FooterTone;
    // Offline first: the session list is stale then, and Enter reconnects.
    if snapshot.online
        && let Some(session) = snapshot
            .sessions
            .iter()
            .find(|session| session.session_id == session_id)
    {
        let what = match session.status {
            SessionStatus::Exited | SessionStatus::Archived => Some("主机上这个会话已结束"),
            SessionStatus::Interrupted => Some("主机上这个会话已中断"),
            SessionStatus::Starting | SessionStatus::Running => {
                (session.run_id != run_id).then_some("主机上这个会话已重新开始")
            }
        };
        if let Some(what) = what {
            return Some(match revive_plan(snapshot, session_id, run_id) {
                Some(RevivePlan::Open(_) | RevivePlan::Resume(_)) => (
                    format!("{what}，按 Enter 在这里继续。"),
                    FooterTone::Warning,
                ),
                Some(RevivePlan::Unavailable(why)) => {
                    (format!("{what}。{why}。"), FooterTone::Quiet)
                }
                None => (format!("{what}。"), FooterTone::Quiet),
            });
        }
    }
    if !snapshot.online {
        return Some(if snapshot.reconnecting {
            (
                "共享工程已断线，正在自动重连… 按 Enter 立即重试".into(),
                FooterTone::Warning,
            )
        } else {
            (
                format!(
                    "{}。按 Enter 重试",
                    snapshot.error.as_deref().unwrap_or("共享工程已断线")
                ),
                FooterTone::Error,
            )
        });
    }
    snapshot
        .error
        .as_ref()
        .map(|error| (error.clone(), FooterTone::Warning))
}

/// What Enter does on a shared-project tab whose run is over (ADR-0278).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RevivePlan {
    /// The Host runs a newer run of this session: show that one in the tab.
    Open(SessionDto),
    /// The session stopped and this participant may resume it.
    Resume(SessionDto),
    /// The session stopped and this participant cannot resume it; why.
    Unavailable(&'static str),
}

/// What Enter should do on a tab showing `run_id` of `session_id`. `None`
/// while that run is the live one, or while the project is offline (Enter
/// reconnects then). The rules for resuming match the window's 续接 button.
fn revive_plan(snapshot: &ProjectSnapshot, session_id: &str, run_id: &str) -> Option<RevivePlan> {
    if !snapshot.online {
        return None;
    }
    let session = snapshot
        .sessions
        .iter()
        .find(|session| session.session_id == session_id)?;
    if matches!(
        session.status,
        SessionStatus::Starting | SessionStatus::Running
    ) {
        return (session.run_id != run_id).then(|| RevivePlan::Open(session.clone()));
    }
    let why = match snapshot.participant.as_ref() {
        None => Some("还没取到你在这个工程里的身份，暂时不能续接"),
        Some(me) if session.owner_id != me.participant_id => Some("只有发起这个会话的人能续接"),
        Some(me) if me.role != ParticipantRole::Engineer => Some("旁观成员不能续接会话"),
        Some(_) if session.native_session_id.is_none() => {
            Some("主机没有记下这个会话的 ID，不能续接")
        }
        Some(_)
            if snapshot
                .project
                .as_ref()
                .is_some_and(|project| project.draining) =>
        {
            Some("主机正在维护，暂时不能续接")
        }
        Some(_) => None,
    };
    Some(why.map_or_else(
        || RevivePlan::Resume(session.clone()),
        RevivePlan::Unavailable,
    ))
}

/// Status line for a connected tab that may not type in `session_id`.
fn watching_notice(
    snapshot: &ProjectSnapshot,
    session_id: &str,
) -> Option<(String, muxdock_ui::FooterTone)> {
    use muxdock_ui::FooterTone;
    let session = snapshot
        .sessions
        .iter()
        .find(|session| session.session_id == session_id)?;
    let me = snapshot.participant.as_ref()?;
    if let Some(controller) = session.controller_id.as_deref()
        && controller != me.participant_id
    {
        let name = snapshot
            .participants
            .iter()
            .find(|participant| participant.participant_id == controller)
            .map_or("其他成员", |participant| participant.nickname.as_str());
        return Some((
            format!("{name} 正在操作这个会话，你在旁观，输入不会发送。"),
            FooterTone::Quiet,
        ));
    }
    Some(if session.owner_id == me.participant_id {
        (
            "正在取回这个会话的输入控制… 按 Enter 重试".into(),
            FooterTone::Warning,
        )
    } else {
        (
            "你在旁观这个会话，输入不会发送。需要输入时请在「共享工程」窗口申请控制。".into(),
            FooterTone::Quiet,
        )
    })
}

/// How long a refused or unconfirmed keystroke or resize stays in its tab's
/// footer (ADR-0263).
const TERMINAL_ERROR_SHOWN_FOR: Duration = Duration::from_secs(10);

/// Footer line for a keystroke or resize of this tab that failed less than
/// `TERMINAL_ERROR_SHOWN_FOR` ago.
fn terminal_notice(
    snapshot: &ProjectSnapshot,
    session_id: &str,
    run_id: &str,
    now: Instant,
) -> Option<(String, muxdock_ui::FooterTone)> {
    let error = snapshot
        .terminal_errors
        .get(&attachment_key(session_id, run_id))?;
    (now.saturating_duration_since(error.at) < TERMINAL_ERROR_SHOWN_FOR)
        .then(|| (error.message.clone(), muxdock_ui::FooterTone::Warning))
}

#[derive(Clone, Copy)]
enum TerminalOperation {
    Input,
    Resize,
}

/// How a keystroke or resize failed.
enum TerminalFailure<'a> {
    /// Locally rejected after enqueue, before writing to the socket.
    Busy,
    /// The local send queue refused it; it never left this computer.
    NotSent(&'a ApiError),
    /// The Host answered with an error.
    Refused(&'a ApiError),
    /// No answer within 30 s, or the connection closed first.
    Unconfirmed,
}

fn terminal_failure_text(operation: TerminalOperation, failure: &TerminalFailure<'_>) -> String {
    let what = match operation {
        TerminalOperation::Input => "输入",
        TerminalOperation::Resize => "终端大小调整",
    };
    match failure {
        TerminalFailure::Busy => format!("共享工程请求过多，这次{what}没有发出，请稍后重试"),
        TerminalFailure::NotSent(error) if error.code == ErrorCode::Unavailable => {
            format!("连接正忙，这次{what}没有发出")
        }
        TerminalFailure::NotSent(error) => format!("这次{what}没有发出：{}", error.message),
        // The Host's input check: control moved to another connection or
        // generation while the key was on its way.
        TerminalFailure::Refused(error) if error.code == ErrorCode::Forbidden => {
            format!("输入控制刚刚变更，主机没有执行这次{what}")
        }
        TerminalFailure::Refused(error) => {
            format!("主机没有执行这次{what}：{}", error.message)
        }
        TerminalFailure::Unconfirmed => {
            format!("这次{what}没有得到主机确认，可能没有生效；不会自动重发")
        }
    }
}

/// The connection that carried a keystroke or resize, and its place in the
/// send order.
struct SentOperation {
    connection_id: String,
    sequence: u64,
}

/// Record how one keystroke or resize of tab `key` ended; true when the
/// tab's footer changed. A failure replaces the tab's last one. A success
/// clears a failure sent before it. A reply for a connection since replaced
/// is dropped: the reconnect started this state afresh.
fn record_terminal_outcome(
    state: &mut ProjectSnapshot,
    key: &str,
    sent: &SentOperation,
    failure: Option<String>,
    now: Instant,
) -> bool {
    if state.connection_id.as_deref() != Some(sent.connection_id.as_str()) {
        return false;
    }
    if let Some(message) = failure {
        state.terminal_errors.insert(
            key.to_owned(),
            TerminalError {
                message,
                sequence: sent.sequence,
                at: now,
            },
        );
        return true;
    }
    let superseded = state
        .terminal_errors
        .get(key)
        .is_some_and(|error| error.sequence < sent.sequence);
    if superseded {
        state.terminal_errors.remove(key);
    }
    superseded
}

impl Drop for ProjectTerminal {
    fn drop(&mut self) {
        self.attachment.closed.store(true, Ordering::SeqCst);
        *self.attachment.sync.lock_or_recover() = ScreenSync::Waiting;
        let key = attachment_key(self.session_id(), self.run_id());
        self.connection.attachments.lock_or_recover().remove(&key);
        self.connection.reclaims.lock_or_recover().remove(&key);
        self.connection
            .state
            .lock_or_recover()
            .terminal_errors
            .remove(&key);
        let _ = self.connection.send_unqueued(
            Command::Detach {
                session_id: self.session_id().into(),
                run_id: self.run_id().into(),
            },
            None,
        );
    }
}

pub struct ProjectWriter {
    connection: Weak<ProjectConnection>,
    attachment: Arc<Attachment>,
}
impl ProjectWriter {
    pub fn new(attached: &Attached) -> Self {
        Self {
            connection: Arc::downgrade(&attached.connection),
            attachment: Arc::clone(&attached.attachment),
        }
    }
}
impl Write for ProjectWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let connection = self.connection.upgrade().ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotConnected, "shared project disconnected")
        })?;
        let lease = connection.input_lease(&self.attachment).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::PermissionDenied,
                "shared project is read-only or disconnected",
            )
        })?;
        let len = bytes.len().min(muxdock_project_proto::INPUT_MAX_BYTES);
        if len == 0 {
            return Ok(0);
        }
        // Serialize submission with the motion worker. A deferred drag must
        // never follow its button release, a paste, or the next key.
        let mut motion = self.attachment.motion.lock_or_recover();
        motion.latest = None;
        let result = connection.send_unqueued(
            Command::Input {
                session_id: self.attachment.session_id.clone(),
                run_id: self.attachment.run_id.clone(),
                control_generation: lease.generation,
                bytes: bytes[..len].to_vec(),
            },
            Some(&lease.connection),
        );
        drop(motion);
        result?;
        Ok(len)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl ProjectConnection {
    /// The Host answers transcript requests (Session Connect, ADR-0287). An
    /// older Host drops the whole connection on a command it cannot parse, so
    /// nothing may send one unless this is true.
    pub fn transcript_read_supported(&self) -> bool {
        self.state.lock_or_recover().transcript_read
    }
    /// Ask the Host for `session_id`'s transcript status and, when
    /// `query.max_bytes > 0`, a byte range of it (ADR-0287).
    ///
    /// # Errors
    ///
    /// The Host cannot read transcripts, is unreachable, refused the
    /// request, or answered with something else.
    pub async fn read_transcript(
        &self,
        session_id: &str,
        run_id: &str,
        query: crate::relay_transcript::TranscriptQuery,
    ) -> Result<crate::relay_transcript::TranscriptReply, String> {
        if !self.transcript_read_supported() {
            return Err("this Host cannot read transcripts".to_owned());
        }
        let result = self
            .request(Command::ReadTranscript {
                session_id: session_id.to_owned(),
                run_id: run_id.to_owned(),
                binding: query.binding,
                offset: query.offset,
                max_bytes: query.max_bytes,
            })
            .await?;
        transcript_reply(result)
    }
    pub fn retry_connection(&self) {
        self.retry.notify_one();
    }
    /// Mark `session_id` as being resumed or reopened from its tab; false
    /// when it already is, so a second Enter sends nothing (ADR-0278).
    pub fn begin_revive(&self, session_id: &str) -> bool {
        let started = self
            .reviving
            .lock_or_recover()
            .insert(session_id.to_owned());
        crate::redraw_signal::notify();
        started
    }
    pub fn end_revive(&self, session_id: &str) {
        self.reviving.lock_or_recover().remove(session_id);
        crate::redraw_signal::notify();
    }
    fn reviving(&self, session_id: &str) -> bool {
        self.reviving.lock_or_recover().contains(session_id)
    }
    pub fn snapshot(&self) -> ProjectSnapshot {
        self.state.lock_or_recover().clone()
    }
    fn input_generation(&self, attachment: &Attachment) -> Option<u64> {
        self.with_input_lease(attachment, |_, generation| generation)
    }
    fn input_lease(&self, attachment: &Attachment) -> Option<InputLease> {
        self.with_input_lease(attachment, |connection, generation| InputLease {
            connection: connection.to_owned(),
            generation,
        })
    }
    fn with_input_lease<T>(
        &self,
        attachment: &Attachment,
        read: impl FnOnce(&str, u64) -> T,
    ) -> Option<T> {
        if !attachment.ready() || attachment.closed.load(Ordering::SeqCst) {
            return None;
        }
        let state = self.state.lock_or_recover();
        let actor = state.participant.as_ref()?;
        let session = state
            .sessions
            .iter()
            .find(|s| s.session_id == attachment.session_id)?;
        let connection = state.connection_id.as_deref()?;
        input_allowed(
            state.online,
            &actor.participant_id,
            session,
            &attachment.run_id,
            connection,
        )
        .then(|| read(connection, session.control_generation))
    }

    /// Caller holds the per-tab motion lock through nonblocking submission.
    /// Motion never sets or clears the footer for a deliberate input.
    fn send_motion(
        self: &Arc<Self>,
        attachment: &Arc<Attachment>,
        queue: &mut MotionQueue,
        lease: InputLease,
        bytes: Vec<u8>,
    ) {
        let response = self
            .handle
            .lock_or_recover()
            .as_ref()
            .filter(|handle| handle.connection_id() == lease.connection)
            .and_then(|handle| {
                handle
                    .try_terminal(
                        Command::Input {
                            session_id: attachment.session_id.clone(),
                            run_id: attachment.run_id.clone(),
                            control_generation: lease.generation,
                            bytes,
                        },
                        TerminalTraffic::Motion,
                    )
                    .ok()
            });
        let Some(response) = response else {
            queue.finish(&lease, false);
            return;
        };
        let weak = Arc::downgrade(self);
        let tab = Arc::downgrade(attachment);
        self.executor.spawn(async move {
            let confirmed = matches!(
                tokio::time::timeout(TERMINAL_REPLY_TIMEOUT, response).await,
                Ok(Ok(TerminalReply::Host(Ok(()))))
            );
            let (Some(connection), Some(attachment)) = (weak.upgrade(), tab.upgrade()) else {
                return;
            };
            let mut queue = attachment.motion.lock_or_recover();
            let current = confirmed && connection.input_lease(&attachment).as_ref() == Some(&lease);
            if let Some(next) = queue.finish(&lease, current) {
                connection.send_motion(&attachment, &mut queue, lease, next);
            }
        });
    }
    pub async fn request(&self, command: Command) -> Result<ApiResult, String> {
        self.request_api(command)
            .await
            .map_err(|error| error.message)
    }
    async fn request_api(&self, command: Command) -> Result<ApiResult, ApiError> {
        let handle = self
            .handle
            .lock_or_recover()
            .clone()
            .ok_or_else(|| ApiError {
                code: ErrorCode::Unavailable,
                message: "shared project disconnected".into(),
            })?;
        handle.request(command).await
    }
    fn send_unqueued(
        self: &Arc<Self>,
        command: Command,
        expected_connection: Option<&str>,
    ) -> io::Result<()> {
        let Some(handle) = self
            .handle
            .lock_or_recover()
            .clone()
            .filter(|handle| expected_connection.is_none_or(|id| handle.connection_id() == id))
        else {
            return Err(io::Error::new(
                io::ErrorKind::NotConnected,
                "shared project disconnected",
            ));
        };
        // A keystroke or resize reports a failure in its own tab's footer,
        // never as a project error; a Detach belongs to a tab that is already
        // gone (ADR-0263).
        let tab = match &command {
            Command::Input {
                session_id, run_id, ..
            } => Some((TerminalOperation::Input, attachment_key(session_id, run_id))),
            Command::Resize {
                session_id, run_id, ..
            } => Some((
                TerminalOperation::Resize,
                attachment_key(session_id, run_id),
            )),
            _ => None,
        };
        let sent = SentOperation {
            connection_id: handle.connection_id().to_owned(),
            sequence: self.sent_operations.fetch_add(1, Ordering::SeqCst),
        };
        let response = match handle.try_terminal(command, TerminalTraffic::Ordered) {
            Ok(response) => response,
            Err(error) => {
                if let Some((operation, key)) = &tab {
                    let text = terminal_failure_text(*operation, &TerminalFailure::NotSent(&error));
                    self.settle_terminal(key, &sent, Some(text));
                }
                return Err(io::Error::new(io::ErrorKind::WouldBlock, error.message));
            }
        };
        let weak = Arc::downgrade(self);
        // This handle belongs to this precise connection; a reconnect cannot
        // pick up an offline keystroke or replay a stale run's input.
        self.executor.spawn(async move {
            let reply = tokio::time::timeout(TERMINAL_REPLY_TIMEOUT, response).await;
            let Some((operation, key)) = tab else {
                return;
            };
            let failure = match &reply {
                Ok(Ok(TerminalReply::Host(Ok(())))) => None,
                Ok(Ok(TerminalReply::Host(Err(error)))) => Some(TerminalFailure::Refused(error)),
                Ok(Ok(TerminalReply::Busy)) => Some(TerminalFailure::Busy),
                Ok(Err(_)) | Err(_) => Some(TerminalFailure::Unconfirmed),
            };
            if let Some(connection) = weak.upgrade() {
                let text = failure.map(|failure| terminal_failure_text(operation, &failure));
                connection.settle_terminal(&key, &sent, text);
            }
        });
        Ok(())
    }
    /// Send the sizes `attachment`'s tab wants, one at a time, until none is
    /// waiting (ADR-0295). Runs while the queue is busy; only the tab's
    /// [`ProjectTerminal::queue_resize`] starts it.
    fn drive_resizes(self: &Arc<Self>, attachment: Arc<Attachment>) {
        let connection = Arc::downgrade(self);
        self.executor.spawn(async move {
            let key = attachment_key(&attachment.session_id, &attachment.run_id);
            loop {
                if attachment.resizes.lock_or_recover().settles() {
                    tokio::time::sleep(RESIZE_SETTLE).await;
                }
                let Some(live) = connection.upgrade() else {
                    attachment.resizes.lock_or_recover().stop();
                    return;
                };
                let Some(generation) = live.input_generation(&attachment) else {
                    attachment.resizes.lock_or_recover().stop();
                    return;
                };
                let shown = attachment
                    .runtime
                    .lock_or_recover()
                    .as_ref()
                    .map(|runtime| {
                        let size = runtime.screen().lock_or_recover().size();
                        (size.cols, size.rows)
                    });
                let Some(wanted) = attachment.resizes.lock_or_recover().next(shown) else {
                    return;
                };
                let (cols, rows) = wanted.size;
                let Some((sent, response)) = live.dispatch_resize(Command::Resize {
                    session_id: attachment.session_id.clone(),
                    run_id: attachment.run_id.clone(),
                    control_generation: generation,
                    cols,
                    rows,
                }) else {
                    // Offline: the reconnect attaches the tab again.
                    attachment.resizes.lock_or_recover().stop();
                    return;
                };
                drop(live);
                let (outcome, failure) = match response {
                    Ok(response) => {
                        match tokio::time::timeout(TERMINAL_REPLY_TIMEOUT, response).await {
                            Ok(Ok(TerminalReply::Host(Ok(())))) => (ResizeOutcome::Confirmed, None),
                            Ok(Ok(TerminalReply::Busy)) => (
                                ResizeOutcome::Refused,
                                Some(terminal_failure_text(
                                    TerminalOperation::Resize,
                                    &TerminalFailure::Busy,
                                )),
                            ),
                            Ok(Ok(TerminalReply::Host(Err(error)))) => (
                                ResizeOutcome::Refused,
                                Some(terminal_failure_text(
                                    TerminalOperation::Resize,
                                    &TerminalFailure::Refused(&error),
                                )),
                            ),
                            Ok(Err(_)) | Err(_) => (
                                ResizeOutcome::Unconfirmed,
                                Some(terminal_failure_text(
                                    TerminalOperation::Resize,
                                    &TerminalFailure::Unconfirmed,
                                )),
                            ),
                        }
                    }
                    Err(error) => (
                        ResizeOutcome::Unconfirmed,
                        Some(terminal_failure_text(
                            TerminalOperation::Resize,
                            &TerminalFailure::NotSent(&error),
                        )),
                    ),
                };
                let report = attachment
                    .resizes
                    .lock_or_recover()
                    .finished(wanted, outcome);
                let Some(live) = connection.upgrade() else {
                    attachment.resizes.lock_or_recover().stop();
                    return;
                };
                if outcome == ResizeOutcome::Confirmed {
                    live.settle_terminal(&key, &sent, None);
                } else if report {
                    live.settle_terminal(&key, &sent, failure);
                }
            }
        });
    }
    /// Queue one resize on the current connection without waiting for it.
    /// `None` when offline; otherwise its place in the send order and the
    /// Host's answer, or why the local queue refused it.
    fn dispatch_resize(
        &self,
        command: Command,
    ) -> Option<(SentOperation, Result<TerminalResponse, ApiError>)> {
        // The handle stays here: holding a clone while the answer is on its
        // way would keep a closed connection's worker alive.
        let handle = self.handle.lock_or_recover().clone()?;
        let sent = SentOperation {
            connection_id: handle.connection_id().to_owned(),
            sequence: self.sent_operations.fetch_add(1, Ordering::SeqCst),
        };
        Some((sent, handle.try_terminal(command, TerminalTraffic::Ordered)))
    }
    /// Apply one keystroke or resize outcome and redraw: at once when the
    /// footer changed, and again when a failure's footer line expires.
    fn settle_terminal(&self, key: &str, sent: &SentOperation, failure: Option<String>) {
        let failed = failure.is_some();
        let changed = record_terminal_outcome(
            &mut self.state.lock_or_recover(),
            key,
            sent,
            failure,
            Instant::now(),
        );
        if !changed {
            return;
        }
        crate::redraw_signal::notify();
        if failed {
            self.executor.spawn(async {
                tokio::time::sleep(TERMINAL_ERROR_SHOWN_FOR).await;
                crate::redraw_signal::notify();
            });
        }
    }
    pub async fn refresh(&self) -> Result<(), String> {
        let id = self.recent.project_id.clone();
        let ApiResult::Sessions { sessions } = self
            .request(Command::ListSessions {
                project_id: id.clone(),
            })
            .await?
        else {
            return Err("unexpected session catalog response".into());
        };
        {
            let mut state = self.state.lock_or_recover();
            state.sessions = sessions;
            state.error = None;
        }
        if let Ok(ApiResult::Participants { participants }) = self
            .request(Command::ListParticipants { project_id: id })
            .await
        {
            self.state.lock_or_recover().participants = participants;
        }
        crate::redraw_signal::notify();
        Ok(())
    }
    /// Keep the existing runtime and tab. Queue once on the current socket
    /// and leave the event loop free to deliver the bootstrap while we wait.
    fn reattach(self: &Arc<Self>, attachment: &Arc<Attachment>) {
        let Some(handle) = self.handle.lock_or_recover().clone() else {
            return;
        };
        if !self.state.lock_or_recover().sessions.iter().any(|session| {
            session.session_id == attachment.session_id
                && session.run_id == attachment.run_id
                && session.status == SessionStatus::Running
        }) {
            return;
        }
        let id = handle.connection_id().to_owned();
        let Some(command) = attachment.begin_retry(&id) else {
            return;
        };
        let response = handle.try_request(command);
        let attachment = Arc::clone(attachment);
        self.executor.spawn(async move {
            let pending = async {
                let reply = response
                    .map_err(|e| e.message)?
                    .await
                    .map_err(|_| "共享工程连接已断开".to_owned())?
                    .map_err(|e| e.message)?;
                if !matches!(reply, ApiResult::Ok) {
                    return Err("主机未确认打开请求".to_owned());
                }
                let notified = attachment.changed.notified();
                if !attachment.ready() {
                    notified.await;
                }
                Ok(())
            };
            if let Err(reason) = tokio::time::timeout(TERMINAL_REPLY_TIMEOUT, pending)
                .await
                .unwrap_or_else(|_| Err("等待主机画面超时".into()))
            {
                attachment.fail_retry(&id, reason);
                crate::redraw_signal::notify();
            }
        });
    }

    pub async fn attach(self: &Arc<Self>, session: SessionDto) -> Result<Attached, String> {
        let attachment = Arc::new(Attachment {
            session_id: session.session_id.clone(),
            run_id: session.run_id.clone(),
            runtime: Mutex::new(None),
            sequence: Mutex::new(0),
            sync: Mutex::new(ScreenSync::Waiting),
            closed: AtomicBool::new(false),
            changed: Notify::new(),
            resizes: Mutex::new(ResizeQueue::default()),
            motion: Mutex::default(),
        });
        let key = attachment_key(&session.session_id, &session.run_id);
        self.attachments
            .lock_or_recover()
            .insert(key.clone(), Arc::downgrade(&attachment));
        let result = async {
            attach_when_ready(
                &session.session_id,
                &session.run_id,
                if session.status == SessionStatus::Starting {
                    60
                } else {
                    3
                },
                Duration::from_millis(500),
                |command| async {
                    if self.snapshot().sessions.iter().any(|current| {
                        current.session_id == session.session_id && current.run_id != session.run_id
                    }) {
                        return Err(ApiError {
                            code: ErrorCode::Conflict,
                            message: "会话已切换运行实例，请打开当前会话".into(),
                        });
                    }
                    self.request_api(command).await
                },
            )
            .await?;
            loop {
                let notified = attachment.changed.notified();
                let runtime = attachment.runtime.lock_or_recover().clone();
                if let Some(runtime) = runtime
                    && attachment.ready()
                {
                    return Ok::<Attached, String>(Attached {
                        connection: Arc::clone(self),
                        attachment: Arc::clone(&attachment),
                        runtime,
                        session,
                    });
                }
                notified.await;
            }
        };
        let result = tokio::time::timeout(Duration::from_secs(30), result)
            .await
            .map_err(|_| "等待终端画面超时，请刷新后重试。原会话未被停止。".to_owned())
            .and_then(std::convert::identity);
        if result.is_err() {
            self.attachments.lock_or_recover().remove(&key);
            let _ = self.send_unqueued(
                Command::Detach {
                    session_id: attachment.session_id.clone(),
                    run_id: attachment.run_id.clone(),
                },
                None,
            );
        }
        result
    }
    /// Take input control back for each tab that lost it to this device's
    /// own dead connection, or whose session nobody controls.
    ///
    /// A reconnect often reaches the Host before the relay reports the old
    /// connection gone. The Host then still names the old connection as the
    /// controller, gives the reattached tab nothing, and later clears the
    /// controller without anyone asking again: the tab stayed online but could
    /// only watch (ADR-0235). Only the session owner may reclaim, and control
    /// held by another participant is never taken.
    pub fn reclaim_lost_control(self: &Arc<Self>) {
        let commands = self.pending_reclaims();
        if commands.is_empty() {
            return;
        }
        let Some(handle) = self.handle.lock_or_recover().clone() else {
            return;
        };
        for command in commands {
            let handle = handle.clone();
            // A refused reclaim means control moved on meanwhile; the next
            // catalog change decides again, so there is nothing to report.
            self.executor.spawn(async move {
                let _ = handle.request(command).await;
            });
        }
    }
    /// The reclaims to send now: one per tab, connection and generation.
    fn pending_reclaims(&self) -> Vec<Command> {
        let attachments = self.live_attachments();
        let (participant_id, connection_id, sessions) = {
            let state = self.state.lock_or_recover();
            let (true, Some(me), Some(connection_id)) = (
                state.online,
                state.participant.as_ref(),
                state.connection_id.as_deref(),
            ) else {
                return Vec::new();
            };
            (
                me.participant_id.clone(),
                connection_id.to_owned(),
                state.sessions.clone(),
            )
        };
        let mut sent = self.reclaims.lock_or_recover();
        attachments
            .iter()
            .filter(|attachment| attachment.ready() && !attachment.closed.load(Ordering::SeqCst))
            .filter_map(|attachment| {
                let session = sessions
                    .iter()
                    .find(|s| s.session_id == attachment.session_id)?;
                if !reclaim_wanted(&participant_id, &connection_id, session, &attachment.run_id) {
                    return None;
                }
                let attempt = (connection_id.clone(), session.control_generation);
                let key = attachment_key(&attachment.session_id, &attachment.run_id);
                if sent.get(&key) == Some(&attempt) {
                    return None;
                }
                sent.insert(key, attempt);
                Some(Command::ReclaimControl {
                    session_id: session.session_id.clone(),
                    run_id: session.run_id.clone(),
                    control_generation: session.control_generation,
                })
            })
            .collect()
    }
    fn live_attachments(&self) -> Vec<Arc<Attachment>> {
        self.attachments
            .lock_or_recover()
            .values()
            .filter_map(Weak::upgrade)
            .collect()
    }
    fn apply_event(&self, event: Event) -> Result<bool, String> {
        match event {
            Event::CatalogChanged { project_id } => return Ok(project_id == self.recent.project_id),
            Event::SessionChanged { session } => {
                if session.project_id != self.recent.project_id {
                    return Err("Host sent another project's session".into());
                }
                let mut state = self.state.lock_or_recover();
                state
                    .sessions
                    .retain(|s| s.session_id != session.session_id);
                state.sessions.push(session);
            }
            Event::ControlRequested {
                session_id,
                participant_id,
                ..
            } => {
                let mut state = self.state.lock_or_recover();
                state.requests.retain(|(session, participant)| {
                    session != &session_id || participant != &participant_id
                });
                if state.requests.len() >= 64 {
                    state.requests.remove(0);
                }
                state.requests.push((session_id, participant_id));
            }
            Event::AccessRevoked { project_id } if project_id == self.recent.project_id => {
                return Err("project access revoked".into());
            }
            Event::TerminalBootstrap {
                session_id,
                run_id,
                snapshot,
            } => {
                let attachment = self
                    .attachments
                    .lock_or_recover()
                    .get(&attachment_key(&session_id, &run_id))
                    .and_then(Weak::upgrade);
                if let Some(attachment) = attachment {
                    if attachment.ready() {
                        *attachment.sync.lock_or_recover() = ScreenSync::Waiting;
                    }
                    let snapshot = snapshot
                        .decode()
                        .map_err(|_| "invalid terminal bootstrap")?;
                    let mut seen = attachment.sequence.lock_or_recover();
                    let mut current = attachment.runtime.lock_or_recover();
                    let base = if let Some(runtime) = current.as_ref() {
                        runtime
                            .restore_bootstrap(snapshot)
                            .map_err(|_| "invalid terminal bootstrap")?
                    } else {
                        let (base, runtime) = TerminalRuntime::from_bootstrap(snapshot)
                            .map_err(|_| "invalid terminal bootstrap")?;
                        *current = Some(runtime);
                        base
                    };
                    drop(current);
                    *seen = base.get();
                    drop(seen);
                    *attachment.sync.lock_or_recover() = ScreenSync::Ready;
                    attachment.changed.notify_waiters();
                }
            }
            Event::TerminalOutput {
                session_id,
                run_id,
                terminal_seq,
                bytes,
            } => self.apply_terminal(&session_id, &run_id, terminal_seq, |runtime| {
                runtime.apply_relay_output_classified(&bytes);
            })?,
            Event::TerminalResized {
                session_id,
                run_id,
                terminal_seq,
                cols,
                rows,
            } => self.apply_terminal(&session_id, &run_id, terminal_seq, |runtime| {
                runtime.apply_relay_resize(cols, rows);
            })?,
            Event::SessionExited {
                session_id, run_id, ..
            } => {
                for attachment in self.live_attachments() {
                    if attachment.session_id == session_id && attachment.run_id == run_id {
                        *attachment.sync.lock_or_recover() = ScreenSync::Waiting;
                    }
                }
                return Ok(true);
            }
            Event::AccessRevoked { .. } => {}
        }
        crate::redraw_signal::notify();
        Ok(false)
    }
    fn apply_terminal(
        &self,
        session_id: &str,
        run_id: &str,
        sequence: u64,
        apply: impl FnOnce(&TerminalRuntime),
    ) -> Result<(), String> {
        let attachment = self
            .attachments
            .lock_or_recover()
            .get(&attachment_key(session_id, run_id))
            .and_then(Weak::upgrade);
        let Some(attachment) = attachment else {
            return Ok(());
        };
        if !attachment.ready() {
            return Err("terminal output arrived before bootstrap".into());
        }
        let mut seen = attachment.sequence.lock_or_recover();
        if seen.checked_add(1) != Some(sequence) {
            *attachment.sync.lock_or_recover() = ScreenSync::Waiting;
            return Err("terminal sequence gap; reattaching".into());
        }
        if let Some(runtime) = attachment.runtime.lock_or_recover().as_ref() {
            apply(runtime);
            *seen = sequence;
        }
        drop(seen);
        Ok(())
    }
}

fn input_allowed(
    online: bool,
    participant_id: &str,
    session: &SessionDto,
    run_id: &str,
    connection_id: &str,
) -> bool {
    online
        && session.run_id == run_id
        && session.status == SessionStatus::Running
        && session.controller_id.as_deref() == Some(participant_id)
        && session.controller_connection_id.as_deref() == Some(connection_id)
}
/// Whether this device should take `run_id`'s control back: it owns the
/// running session, and either nobody controls it or the controller is this
/// participant on a connection other than the current one.
fn reclaim_wanted(
    participant_id: &str,
    connection_id: &str,
    session: &SessionDto,
    run_id: &str,
) -> bool {
    session.run_id == run_id
        && session.status == SessionStatus::Running
        && session.owner_id == participant_id
        && session.controller_id.as_deref().is_none_or(|controller| {
            controller == participant_id
                && session.controller_connection_id.as_deref() != Some(connection_id)
        })
}
fn attachment_key(session_id: &str, run_id: &str) -> String {
    format!("{session_id}/{run_id}")
}

/// A Host's `ReadTranscript` answer as Session Connect sees it (ADR-0287).
fn transcript_reply(result: ApiResult) -> Result<crate::relay_transcript::TranscriptReply, String> {
    use crate::relay_transcript::{RelayRead, TranscriptReply};
    use muxdock_core::agent_dock::StatusHint;
    use muxdock_project_proto::api::{AgentStatusDto, TranscriptReadDto};
    let ApiResult::Transcript {
        binding,
        status,
        input_idle_ms,
        read,
    } = result
    else {
        return Err("the Host answered a transcript request with something else".to_owned());
    };
    let status = status.map(|status| match status {
        AgentStatusDto::Busy => StatusHint::Running,
        AgentStatusDto::Waiting => StatusHint::Waiting,
        AgentStatusDto::Idle => StatusHint::Idle,
    });
    let read = match read {
        TranscriptReadDto::Bytes {
            file_len,
            bytes_b64,
        } => TranscriptReadDto::decode_bytes(&bytes_b64).map_or_else(
            || RelayRead::Failed("the Host sent transcript bytes that are not base64".to_owned()),
            |bytes| RelayRead::Bytes { file_len, bytes },
        ),
        TranscriptReadDto::Missing => RelayRead::Missing,
        TranscriptReadDto::Unbound => RelayRead::Unbound,
        TranscriptReadDto::BindingChanged => RelayRead::BindingChanged,
        TranscriptReadDto::Failed { reason } => RelayRead::Failed(reason),
    };
    Ok(TranscriptReply {
        binding,
        status,
        input_idle_ms,
        read,
    })
}

/// Retry only read-only attachment while the independently started runner is
/// preparing. Every attempt retains the original session and run identity.
async fn attach_when_ready<F, Fut>(
    session_id: &str,
    run_id: &str,
    attempts: u16,
    delay: Duration,
    mut request: F,
) -> Result<(), String>
where
    F: FnMut(Command) -> Fut,
    Fut: std::future::Future<Output = Result<ApiResult, ApiError>>,
{
    for attempt in 0..attempts {
        match request(Command::Attach {
            session_id: session_id.into(),
            run_id: run_id.into(),
        })
        .await
        {
            Ok(ApiResult::Ok) => return Ok(()),
            Ok(_) => return Err("unexpected terminal attachment response".into()),
            Err(error) if error.code == ErrorCode::Unavailable && attempt + 1 < attempts => {
                tokio::time::sleep(delay).await;
            }
            Err(error) => return Err(error.message),
        }
    }
    Err("会话仍在准备中，请稍后再次打开；不会重新创建会话".into())
}

pub async fn join(
    invite: ProjectInvite,
    nickname: String,
    secrets: Arc<dyn SecretStore>,
) -> Result<Arc<ProjectConnection>, String> {
    let host = host_id(&invite.host_public_key).map_err(|error| error.to_string())?;
    let recent = RecentProject {
        project_id: invite.project_id.clone(),
        broker_url: invite.broker_url.clone(),
        host_public_key: invite.host_public_key.clone(),
        label: invite.project_id.clone(),
        credential_key: format!("shared-project:{host}:{}", invite.project_id),
    };
    establish(recent, Some((invite.invite_secret, nickname)), secrets).await
}

pub async fn reconnect(
    recent: RecentProject,
    secrets: Arc<dyn SecretStore>,
) -> Result<Arc<ProjectConnection>, String> {
    establish(recent, None, secrets).await
}

const REJOIN_HINT: &str = "本机的工程授权已失效。请在“加入工程”中粘贴有效的工程邀请并填写昵称。若设备已被撤销，请联系管理员。";

// Both requests use the same pinned connection and therefore the same device
// key. Only an explicit Join supplies an invitation, never a Recent click.
async fn authenticate_project<F, Fut>(
    project_id: &str,
    credentials: &mut Credentials,
    invitation: Option<(String, String)>,
    mut request: F,
) -> Result<ProjectSnapshot, String>
where
    F: FnMut(Command) -> Fut,
    Fut: std::future::Future<Output = Result<ApiResult, ApiError>>,
{
    let reconnected = if credentials.participant_secret.is_empty() {
        None
    } else {
        match request(Command::Reconnect {
            project_id: project_id.into(),
            participant_secret: credentials.participant_secret.clone(),
        })
        .await
        {
            Ok(reply) => Some(reply),
            Err(error) if error.code == ErrorCode::Unauthorized => None,
            Err(error) => return Err(error.message),
        }
    };
    let joining = reconnected.is_none();
    let reply = if let Some(reply) = reconnected {
        reply
    } else {
        let (invite_secret, nickname) = invitation.ok_or(REJOIN_HINT)?;
        request(Command::JoinProject {
            project_id: project_id.into(),
            nickname,
            invite_secret,
        })
        .await
        .map_err(|error| error.message)?
    };
    let ApiResult::Authenticated {
        participant,
        participant_secret,
        upload_max_bytes,
        transcript_read,
    } = reply
    else {
        return Err("Host did not authenticate project membership".into());
    };
    if participant.project_id != project_id
        || participant.revoked
        || (joining && participant_secret.is_empty())
    {
        return Err("Host returned an invalid project identity".into());
    }
    if !participant_secret.is_empty() {
        credentials.participant_secret.zeroize();
        credentials.participant_secret = participant_secret;
    }
    credentials.nickname.clone_from(&participant.nickname);
    Ok(ProjectSnapshot {
        online: true,
        participant: Some(participant),
        upload_max_bytes,
        transcript_read,
        ..ProjectSnapshot::default()
    })
}

async fn establish(
    mut recent: RecentProject,
    invitation: Option<(String, String)>,
    secrets: Arc<dyn SecretStore>,
) -> Result<Arc<ProjectConnection>, String> {
    let saved = secrets
        .get(&recent.credential_key)
        .map_err(|error| error.to_string())?
        .map(Zeroizing::new);
    let mut credentials: Credentials = if let Some(saved) = saved {
        serde_json::from_str(&saved).map_err(|_| "saved shared project credential is invalid")?
    } else {
        let (_, nickname) = invitation.as_ref().ok_or(REJOIN_HINT)?;
        let key = KeyPair::generate().map_err(|error| error.to_string())?;
        let fresh = Credentials {
            device_secret: STANDARD.encode(key.secret_bytes().as_ref()),
            participant_secret: String::new(),
            nickname: nickname.clone(),
        };
        // Preserve the first device key even if the admission reply is lost.
        save_credentials(secrets.as_ref(), &recent, &fresh)?;
        fresh
    };
    let key = key_from_credentials(&credentials)?;
    let client = connect_endpoint(
        &recent.broker_url,
        &recent.host_public_key,
        &key,
        ClientOptions::default(),
    )
    .await
    .map_err(|error| error.message)?;
    let mut snapshot = authenticate_project(
        &recent.project_id,
        &mut credentials,
        invitation,
        |command| client.handle.request(command),
    )
    .await?;
    save_credentials(secrets.as_ref(), &recent, &credentials)?;
    snapshot.connection_id = Some(client.handle.connection_id().into());
    if let Ok(ApiResult::Projects { projects }) = client.handle.request(Command::ListProjects).await
    {
        snapshot.project = projects
            .into_iter()
            .find(|p| p.project_id == recent.project_id);
        if let Some(project) = snapshot.project.as_ref() {
            recent.label.clone_from(&project.name);
        }
    }
    remember(&recent)?;
    let connection = Arc::new(ProjectConnection {
        recent,
        state: Mutex::new(snapshot),
        handle: Mutex::new(Some(client.handle.clone())),
        attachments: Mutex::new(HashMap::new()),
        executor: tokio::runtime::Handle::current(),
        retry: Notify::new(),
        reclaims: Mutex::new(HashMap::new()),
        sent_operations: AtomicU64::new(0),
        reviving: Mutex::new(std::collections::HashSet::new()),
    });
    connection.refresh().await?;
    tokio::spawn(maintain(Arc::clone(&connection), client, credentials));
    Ok(connection)
}

async fn maintain(
    connection: Arc<ProjectConnection>,
    mut client: ClientConnection,
    credentials: Credentials,
) {
    loop {
        while let Some(event) = client.events.recv().await {
            let control_may_have_changed = matches!(
                event,
                Event::SessionChanged { .. } | Event::TerminalBootstrap { .. }
            );
            match connection.apply_event(event) {
                Ok(true) => {
                    let clone = Arc::clone(&connection);
                    tokio::spawn(async move {
                        let _ = clone.refresh().await;
                        clone.reclaim_lost_control();
                    });
                }
                Ok(false) => {
                    if control_may_have_changed {
                        connection.reclaim_lost_control();
                    }
                }
                Err(error) => {
                    connection.state.lock_or_recover().error = Some(error);
                    client.handle.close().await;
                    break;
                }
            }
        }
        *connection.handle.lock_or_recover() = None;
        {
            let mut state = connection.state.lock_or_recover();
            state.online = false;
            state.connection_id = None;
            state.reconnecting = true;
        }
        for attachment in connection.live_attachments() {
            *attachment.sync.lock_or_recover() = ScreenSync::Waiting;
        }
        crate::redraw_signal::notify();
        // Keep trying for as long as the network may come back (a laptop
        // closed overnight, a Wi-Fi switch). Only a Host that rejects the
        // saved credential stops the loop; Enter in the tab retries at once.
        let mut restored = None;
        let mut rejected = None;
        let mut attempt = 0_u32;
        while restored.is_none() && rejected.is_none() {
            tokio::select! {
                () = tokio::time::sleep(reconnect_delay(attempt)) => {},
                () = connection.retry.notified() => {},
            }
            attempt = attempt.saturating_add(1);
            let Ok(key) = key_from_credentials(&credentials) else {
                rejected = Some("saved shared project credential is invalid".to_string());
                break;
            };
            let Ok(next) = connect_endpoint(
                &connection.recent.broker_url,
                &connection.recent.host_public_key,
                &key,
                ClientOptions::default(),
            )
            .await
            else {
                continue;
            };
            let auth = next
                .handle
                .request(Command::Reconnect {
                    project_id: connection.recent.project_id.clone(),
                    participant_secret: credentials.participant_secret.clone(),
                })
                .await;
            match auth {
                Ok(ApiResult::Authenticated {
                    participant,
                    upload_max_bytes,
                    transcript_read,
                    ..
                }) if !participant.revoked => {
                    // A Host upgraded while offline gains uploads and
                    // transcript reads here.
                    let mut state = connection.state.lock_or_recover();
                    state.participant = Some(participant);
                    state.upload_max_bytes = upload_max_bytes;
                    state.transcript_read = transcript_read;
                    drop(state);
                    restored = Some(next);
                }
                Ok(ApiResult::Authenticated { .. }) => {
                    rejected = Some("你已被移出这个共享工程".to_string());
                }
                Err(error) if error.code == ErrorCode::Unauthorized => {
                    rejected = Some(REJOIN_HINT.into());
                }
                Err(error) if credential_rejected(error.code) => {
                    rejected = Some(error.message);
                }
                _ => next.handle.close().await,
            }
        }
        let Some(next) = restored else {
            {
                let mut state = connection.state.lock_or_recover();
                state.reconnecting = false;
                state.error = rejected;
            }
            crate::redraw_signal::notify();
            connection.retry.notified().await;
            continue;
        };
        *connection.handle.lock_or_recover() = Some(next.handle.clone());
        {
            let mut state = connection.state.lock_or_recover();
            state.online = true;
            state.connection_id = Some(next.handle.connection_id().into());
            state.error = None;
            state.terminal_errors.clear();
            state.reconnecting = false;
        }
        client = next;
        let _ = connection.refresh().await;
        for attachment in connection.live_attachments() {
            // A first open has its own attach task. Restore already-mounted tabs.
            if attachment.runtime.lock_or_recover().is_some() {
                connection.reattach(&attachment);
            }
        }
        // Reconnect does not rotate credentials. An older tab must never
        // overwrite a subsequent explicit admission with its cached secret.
        crate::redraw_signal::notify();
    }
}

/// Wait before reconnect attempt `attempt`: 1, 2, 4, 8, 16, 30, 30, 30 s,
/// then once a minute for as long as the tab stays open.
fn reconnect_delay(attempt: u32) -> Duration {
    if attempt < 8 {
        Duration::from_secs((1_u64 << attempt).min(30))
    } else {
        Duration::from_secs(60)
    }
}

/// Host answers that mean the saved participant credential will never work
/// again, so retrying is pointless until the user acts.
const fn credential_rejected(code: ErrorCode) -> bool {
    matches!(
        code,
        ErrorCode::Unauthorized | ErrorCode::Forbidden | ErrorCode::NotFound
    )
}

fn key_from_credentials(credentials: &Credentials) -> Result<KeyPair, String> {
    let bytes = Zeroizing::new(
        STANDARD
            .decode(&credentials.device_secret)
            .map_err(|_| "invalid saved device key")?,
    );
    KeyPair::from_secret_bytes(&bytes).map_err(|error| error.to_string())
}
fn save_credentials(
    secrets: &dyn SecretStore,
    recent: &RecentProject,
    credentials: &Credentials,
) -> Result<(), String> {
    let json =
        Zeroizing::new(serde_json::to_string(credentials).map_err(|error| error.to_string())?);
    secrets
        .set(&recent.credential_key, &json)
        .map_err(|error| error.to_string())
}
pub fn recent_projects() -> Vec<RecentProject> {
    muxdock_platform::paths::data_dir()
        .and_then(|path| std::fs::read(path.join("recent_shared_projects.json")).ok())
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}
pub fn remember_admin(
    invite: &ProjectInvite,
    url: &str,
    secrets: &dyn SecretStore,
) -> Result<(), String> {
    let host = host_id(&invite.host_public_key).map_err(|error| error.to_string())?;
    let recent = RecentProject {
        project_id: "admin".into(),
        broker_url: invite.broker_url.clone(),
        host_public_key: invite.host_public_key.clone(),
        label: "Host 管理".into(),
        credential_key: format!("shared-project-admin:{host}"),
    };
    secrets
        .set(&recent.credential_key, url)
        .map_err(|error| error.to_string())?;
    remember(&recent)
}
fn remember(recent: &RecentProject) -> Result<(), String> {
    let directory =
        muxdock_platform::paths::data_dir().ok_or("application data directory unavailable")?;
    let mut records = recent_projects();
    records.retain(|record| record.credential_key != recent.credential_key);
    records.insert(0, recent.clone());
    records.truncate(32);
    std::fs::create_dir_all(&directory).map_err(|error| error.to_string())?;
    let path = directory.join("recent_shared_projects.json");
    let bytes = serde_json::to_vec_pretty(&records).map_err(|error| error.to_string())?;
    muxdock_platform::host_service::write_private_atomic(&path, &bytes)
        .map_err(|error| error.to_string())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use muxdock_project_proto::api::{ParticipantRole, Tool};

    fn session() -> SessionDto {
        SessionDto {
            session_id: "session-1".into(),
            project_id: "project-1".into(),
            owner_id: "owner-1".into(),
            run_id: "run-1".into(),
            title: "Task".into(),
            tool: Tool::Claude,
            status: SessionStatus::Running,
            controller_id: Some("owner-1".into()),
            controller_connection_id: Some("connection-1".into()),
            control_generation: 7,
            cols: 80,
            rows: 24,
            created_at_ms: 1,
            native_session_id: None,
        }
    }
    #[test]
    fn tab_notice_explains_disconnects_and_dead_runs() {
        use muxdock_ui::FooterTone;
        let online = ProjectSnapshot {
            online: true,
            sessions: vec![session()],
            ..ProjectSnapshot::default()
        };
        assert_eq!(project_notice(&online, "session-1", "run-1"), None);

        let retrying = ProjectSnapshot {
            online: false,
            reconnecting: true,
            ..online.clone()
        };
        let (text, tone) = project_notice(&retrying, "session-1", "run-1").unwrap();
        assert!(
            text.contains("正在自动重连") && text.contains("按 Enter"),
            "{text}"
        );
        assert_eq!(tone, FooterTone::Warning);

        let rejected = ProjectSnapshot {
            reconnecting: false,
            error: Some("主机不再接受这台电脑的凭据（revoked），请用邀请链接重新加入".into()),
            ..retrying
        };
        let (text, tone) = project_notice(&rejected, "session-1", "run-1").unwrap();
        assert!(
            text.starts_with("主机不再接受") && text.ends_with("按 Enter 重试"),
            "{text}"
        );
        assert_eq!(tone, FooterTone::Error);

        // The Host runs a newer run: Enter shows it in this tab (ADR-0278).
        let restarted = project_notice(&online, "session-1", "run-0").unwrap();
        assert_eq!(
            restarted,
            (
                "主机上这个会话已重新开始，按 Enter 在这里继续。".into(),
                FooterTone::Warning
            )
        );

        // Stopped, and nobody here may resume it: the footer says why.
        let mut ended = online.clone();
        ended.sessions[0].status = SessionStatus::Exited;
        assert_eq!(
            project_notice(&ended, "session-1", "run-1").unwrap(),
            (
                "主机上这个会话已结束。还没取到你在这个工程里的身份，暂时不能续接。".into(),
                FooterTone::Quiet
            )
        );
        // Stopped and resumable by its owner: Enter continues it here.
        ended.participant = Some(owner());
        ended.sessions[0].native_session_id = Some("native-1".into());
        assert_eq!(
            project_notice(&ended, "session-1", "run-1").unwrap(),
            (
                "主机上这个会话已结束，按 Enter 在这里继续。".into(),
                FooterTone::Warning
            )
        );
        // Offline wins: the session list is stale and Enter reconnects.
        let stale = ProjectSnapshot {
            online: false,
            reconnecting: true,
            ..ended
        };
        assert!(
            project_notice(&stale, "session-1", "run-1")
                .unwrap()
                .0
                .contains("正在自动重连")
        );

        let broken = ProjectSnapshot {
            error: Some("invalid terminal bootstrap".into()),
            ..online
        };
        assert_eq!(
            project_notice(&broken, "session-1", "run-1").unwrap(),
            ("invalid terminal bootstrap".into(), FooterTone::Warning)
        );
    }

    fn owner() -> ParticipantDto {
        ParticipantDto {
            participant_id: "owner-1".into(),
            project_id: "project-1".into(),
            nickname: "Engineer".into(),
            role: ParticipantRole::Engineer,
            revoked: false,
        }
    }

    #[test]
    fn enter_on_a_finished_run_reopens_or_resumes_only_when_allowed() {
        let mut snapshot = ProjectSnapshot {
            online: true,
            participant: Some(owner()),
            project: Some(ProjectDto {
                project_id: "project-1".into(),
                name: "Team".into(),
                path: "/srv/team".into(),
                allowed_tools: vec![Tool::Claude],
                max_sessions: 4,
                max_sessions_per_participant: 2,
                draining: false,
            }),
            sessions: vec![session()],
            ..ProjectSnapshot::default()
        };
        // The live run: Enter types as usual.
        assert_eq!(revive_plan(&snapshot, "session-1", "run-1"), None);
        // A tab of an older run while a newer one runs: open the newer run.
        assert_eq!(
            revive_plan(&snapshot, "session-1", "run-0"),
            Some(RevivePlan::Open(session()))
        );
        // Unknown session: nothing to do.
        assert_eq!(revive_plan(&snapshot, "session-9", "run-1"), None);

        snapshot.sessions[0].status = SessionStatus::Exited;
        snapshot.sessions[0].native_session_id = Some("native-1".into());
        let stopped = snapshot.sessions[0].clone();
        for status in [
            SessionStatus::Exited,
            SessionStatus::Interrupted,
            SessionStatus::Archived,
        ] {
            snapshot.sessions[0].status = status;
            let expected = SessionDto {
                status,
                ..stopped.clone()
            };
            assert_eq!(
                revive_plan(&snapshot, "session-1", "run-1"),
                Some(RevivePlan::Resume(expected.clone()))
            );
            // An older run's tab resumes the session's current run.
            assert_eq!(
                revive_plan(&snapshot, "session-1", "run-0"),
                Some(RevivePlan::Resume(expected))
            );
        }

        // The refusal's reason, or "" when Enter would not be refused.
        let refused = |snapshot: &ProjectSnapshot| match revive_plan(snapshot, "session-1", "run-1")
        {
            Some(RevivePlan::Unavailable(why)) => why,
            _ => "",
        };
        let mut other = snapshot.clone();
        other.participant.as_mut().unwrap().participant_id = "engineer-2".into();
        assert!(refused(&other).contains("只有发起"));
        let mut observer = snapshot.clone();
        observer.participant.as_mut().unwrap().role = ParticipantRole::Observer;
        assert!(refused(&observer).contains("旁观"));
        let mut no_id = snapshot.clone();
        no_id.sessions[0].native_session_id = None;
        assert!(refused(&no_id).contains("没有记下"));
        let mut draining = snapshot.clone();
        draining.project.as_mut().unwrap().draining = true;
        assert!(refused(&draining).contains("维护"));

        // Offline: Enter reconnects instead.
        snapshot.online = false;
        assert_eq!(revive_plan(&snapshot, "session-1", "run-1"), None);
    }

    /// Resuming or reopening a session whose older run has a tab puts the
    /// new run in that tab's place instead of adding a tab (ADR-0278).
    #[tokio::test]
    async fn a_new_run_of_an_open_session_takes_its_tabs_place() {
        use muxdock_core::vt::{ScreenBuffer, ScreenSize};
        let connection = connection();
        let attached = |session_id: &str, run_id: &str| {
            let runtime =
                TerminalRuntime::new(Arc::new(Mutex::new(ScreenBuffer::new(ScreenSize {
                    cols: 80,
                    rows: 24,
                }))));
            Attached {
                connection: Arc::clone(&connection),
                attachment: Arc::new(Attachment {
                    session_id: session_id.into(),
                    run_id: run_id.into(),
                    runtime: Mutex::new(Some(Arc::clone(&runtime))),
                    sequence: Mutex::new(0),
                    sync: Mutex::new(ScreenSync::Ready),
                    closed: AtomicBool::new(false),
                    changed: Notify::new(),
                    resizes: Mutex::new(ResizeQueue::default()),
                    motion: Mutex::default(),
                }),
                runtime,
                session: SessionDto {
                    session_id: session_id.into(),
                    run_id: run_id.into(),
                    ..session()
                },
            }
        };
        let mut app = crate::MuxDockApp::new_inner();
        let window = app.active_window_id().unwrap();
        let leaf = app.windows.get(&window).unwrap().tree.root();
        app.install_shared_project_terminal(&attached("session-1", "run-0"));
        app.install_shared_project_terminal(&attached("session-2", "run-1"));
        let shown = |app: &crate::MuxDockApp| {
            let (tabs, active) = app
                .windows
                .get(&window)
                .unwrap()
                .tree
                .tabs_of(leaf)
                .unwrap();
            let runs: Vec<(String, String)> = tabs
                .iter()
                .map(|view| {
                    let project = app.sessions[crate::session::view_sidx(view)]
                        .as_ref()
                        .unwrap()
                        .project_share
                        .as_ref()
                        .unwrap();
                    (project.session_id().to_owned(), project.run_id().to_owned())
                })
                .collect();
            (runs, active)
        };
        let pair = |session: &str, run: &str| (session.to_owned(), run.to_owned());
        assert_eq!(
            shown(&app),
            (
                vec![pair("session-1", "run-0"), pair("session-2", "run-1")],
                1
            )
        );

        app.install_shared_project_terminal(&attached("session-1", "run-1"));
        assert_eq!(
            shown(&app),
            (
                vec![pair("session-1", "run-1"), pair("session-2", "run-1")],
                0
            )
        );
    }

    #[test]
    fn a_failed_keystroke_shows_only_in_its_tab_footer_and_expires() {
        use muxdock_ui::FooterTone;
        let mut state = ProjectSnapshot {
            online: true,
            connection_id: Some("connection-1".into()),
            sessions: vec![session()],
            ..ProjectSnapshot::default()
        };
        let now = Instant::now();
        let key = attachment_key("session-1", "run-1");
        let sent = |sequence| SentOperation {
            connection_id: "connection-1".into(),
            sequence,
        };
        let lease_changed = ApiError {
            code: ErrorCode::Forbidden,
            message: "This connection is viewing only or its control lease changed".into(),
        };
        let text = terminal_failure_text(
            TerminalOperation::Input,
            &TerminalFailure::Refused(&lease_changed),
        );
        assert_eq!(text, "输入控制刚刚变更，主机没有执行这次输入");
        assert!(record_terminal_outcome(
            &mut state,
            &key,
            &sent(5),
            Some(text.clone()),
            now
        ));
        assert_eq!(state.error, None, "a refused keystroke is no project error");
        assert_eq!(
            terminal_notice(&state, "session-1", "run-1", now + Duration::from_secs(9)),
            Some((text, FooterTone::Warning))
        );
        assert_eq!(
            terminal_notice(&state, "session-2", "run-1", now),
            None,
            "other tabs stay quiet"
        );
        assert_eq!(
            terminal_notice(&state, "session-1", "run-1", now + TERMINAL_ERROR_SHOWN_FOR),
            None,
            "the line expires"
        );

        // A keystroke sent before the failure and confirmed after it keeps
        // the failure; the next one clears it.
        assert!(!record_terminal_outcome(
            &mut state,
            &key,
            &sent(4),
            None,
            now
        ));
        assert!(state.terminal_errors.contains_key(&key));
        assert!(record_terminal_outcome(
            &mut state,
            &key,
            &sent(6),
            None,
            now
        ));
        assert_eq!(terminal_notice(&state, "session-1", "run-1", now), None);

        // A late reply on a connection since replaced is dropped.
        let replaced = SentOperation {
            connection_id: "old-connection".into(),
            sequence: 7,
        };
        assert!(!record_terminal_outcome(
            &mut state,
            &key,
            &replaced,
            Some("late".into()),
            now
        ));
        assert!(state.terminal_errors.is_empty());
    }

    #[test]
    fn a_motion_burst_sends_only_the_first_and_latest_position() {
        let mut queue = MotionQueue::default();
        let lease = InputLease {
            connection: "one".into(),
            generation: 7,
        };
        assert!(queue.offer(&lease, b"first"));
        for col in 0..1000 {
            assert!(!queue.offer(&lease, format!("\x1b[<35;{col};1M").as_bytes()));
        }
        assert_eq!(queue.finish(&lease, true).unwrap(), b"\x1b[<35;999;1M");
        assert!(!queue.offer(&lease, b"not replayed"));
        assert!(queue.finish(&lease, false).is_none());
        assert!(queue.offer(&lease, b"fresh"));
    }

    #[test]
    fn a_motion_reply_cannot_advance_a_new_connection_or_control_generation() {
        let old = InputLease {
            connection: "one".into(),
            generation: 7,
        };
        for new in [
            InputLease {
                connection: "two".into(),
                generation: 7,
            },
            InputLease {
                connection: "one".into(),
                generation: 8,
            },
        ] {
            let mut queue = MotionQueue::default();
            assert!(queue.offer(&old, b"old"));
            assert!(!queue.offer(&old, b"stale"));
            assert!(queue.offer(&new, b"new"));
            assert!(!queue.offer(&new, b"latest"));
            assert!(queue.finish(&old, true).is_none());
            assert_eq!(queue.finish(&new, true).unwrap(), b"latest");
            assert!(queue.finish(&new, true).is_none());
        }
    }

    #[tokio::test]
    async fn ordered_input_discards_deferred_motion_even_when_submission_fails() {
        let connection = connection();
        let attachment = attachment();
        let lease = connection.input_lease(&attachment).unwrap();
        let mut writer = ProjectWriter {
            connection: Arc::downgrade(&connection),
            attachment: Arc::clone(&attachment),
        };
        for bytes in [b"\r".as_slice(), b"\x1b[<0;2;3m", b"\x1b[200~text\x1b[201~"] {
            assert!(attachment.motion.lock_or_recover().offer(&lease, b"first"));
            assert!(
                !attachment
                    .motion
                    .lock_or_recover()
                    .offer(&lease, b"deferred")
            );
            assert!(
                writer.write_all(bytes).is_err(),
                "no socket in this fixture"
            );
            assert!(
                attachment
                    .motion
                    .lock_or_recover()
                    .finish(&lease, true)
                    .is_none()
            );
        }
    }

    /// ADR-0295: a window drag sent a resize per cell boundary, and the
    /// Host's redraws kept arriving after the drag ended.
    #[test]
    fn a_drag_sends_one_resize_at_a_time_and_only_the_latest() {
        let mut queue = ResizeQueue::default();
        assert!(
            queue.want((100, 30), true),
            "the first size starts a sender"
        );
        assert!(!queue.want((101, 30), true));
        assert!(!queue.want((102, 30), true));
        assert!(queue.settles());
        let first = queue.next(Some((80, 24))).unwrap();
        assert_eq!(first.size, (102, 30), "only the latest goes out");

        // Sizes asked for while it is on its way wait, and only the last one
        // goes next.
        assert!(!queue.want((110, 30), true));
        assert!(!queue.want((120, 30), true));
        assert!(!queue.finished(first, ResizeOutcome::Confirmed));
        let second = queue.next(Some((102, 30))).unwrap();
        assert_eq!(second.size, (120, 30));
        assert!(!queue.finished(second, ResizeOutcome::Confirmed));
        assert_eq!(queue.next(Some((120, 30))), None, "nothing waits");

        assert!(
            queue.want((90, 30), true),
            "an idle tab starts a new sender"
        );
    }

    /// ADR-0295: the size the tab's screen already shows is skipped, unless
    /// another size went out since. 重新排版's restore comes 50 ms after its
    /// one-column nudge, before the Host's new screen arrives; it used to be
    /// skipped, leaving the Host one column narrow.
    #[test]
    fn a_size_the_screen_shows_is_skipped_unless_another_was_sent_since() {
        let mut queue = ResizeQueue::default();
        assert!(queue.want((80, 24), true));
        assert_eq!(queue.next(Some((80, 24))), None);

        assert!(queue.want((79, 24), false));
        assert!(!queue.settles(), "the nudge goes out without the wait");
        let nudge = queue.next(Some((80, 24))).unwrap();
        assert_eq!(nudge.size, (79, 24));
        assert!(!queue.want((80, 24), true));
        assert!(!queue.finished(nudge, ResizeOutcome::Confirmed));
        assert_eq!(
            queue.next(Some((80, 24))).map(|wanted| wanted.size),
            Some((80, 24)),
            "the restore goes out though the screen still shows 80 columns"
        );
    }

    /// ADR-0295: a resize is safe to repeat, so one without an answer goes
    /// out once more before the footer reports it; a refusal is reported at
    /// once, and a newer size replaces the repeat.
    #[test]
    fn an_unanswered_resize_is_sent_once_more_before_it_is_reported() {
        let mut queue = ResizeQueue::default();
        queue.want((100, 30), true);
        let sent = queue.next(None).unwrap();
        assert!(!queue.finished(sent, ResizeOutcome::Unconfirmed));
        assert!(!queue.settles(), "the repeat does not wait");
        let repeat = queue.next(None).unwrap();
        assert_eq!(repeat.size, (100, 30));
        assert!(repeat.retry);
        assert!(queue.finished(repeat, ResizeOutcome::Unconfirmed));
        assert_eq!(queue.next(None), None);

        queue.want((100, 30), true);
        let sent = queue.next(None).unwrap();
        assert!(!queue.want((110, 30), true));
        assert!(!queue.finished(sent, ResizeOutcome::Unconfirmed));
        assert_eq!(queue.next(None).map(|wanted| wanted.size), Some((110, 30)));

        let mut queue = ResizeQueue::default();
        queue.want((100, 30), true);
        let sent = queue.next(None).unwrap();
        assert!(queue.finished(sent, ResizeOutcome::Refused));
        assert_eq!(queue.next(None), None);
    }

    #[tokio::test]
    async fn a_tab_without_control_queues_no_resize() {
        let connection = connection();
        let attachment = attachment();
        connection.state.lock_or_recover().sessions[0].controller_connection_id =
            Some("connection-2".into());
        let terminal = ProjectTerminal {
            connection: Arc::clone(&connection),
            attachment: Arc::clone(&attachment),
        };
        terminal.resize(120, 40);
        assert!(!attachment.resizes.lock_or_recover().busy);
        assert_eq!(attachment.resizes.lock_or_recover().wanted, None);
        // Dropping the tab detaches it; keep the connection's map tidy.
        drop(terminal);
    }

    #[test]
    fn terminal_failure_texts_say_what_did_not_happen() {
        assert_eq!(
            terminal_failure_text(TerminalOperation::Input, &TerminalFailure::Busy),
            "共享工程请求过多，这次输入没有发出，请稍后重试"
        );
        let busy = ApiError {
            code: ErrorCode::Unavailable,
            message: "project connection is closed or busy".into(),
        };
        assert_eq!(
            terminal_failure_text(TerminalOperation::Input, &TerminalFailure::NotSent(&busy)),
            "连接正忙，这次输入没有发出"
        );
        let lease_changed = ApiError {
            code: ErrorCode::Forbidden,
            message: "This connection is viewing only or its control lease changed".into(),
        };
        assert_eq!(
            terminal_failure_text(
                TerminalOperation::Resize,
                &TerminalFailure::Refused(&lease_changed)
            ),
            "输入控制刚刚变更，主机没有执行这次终端大小调整"
        );
        assert_eq!(
            terminal_failure_text(TerminalOperation::Input, &TerminalFailure::Unconfirmed),
            "这次输入没有得到主机确认，可能没有生效；不会自动重发"
        );
        let other = ApiError {
            code: ErrorCode::Conflict,
            message: "Session is not running".into(),
        };
        assert_eq!(
            terminal_failure_text(TerminalOperation::Input, &TerminalFailure::Refused(&other)),
            "主机没有执行这次输入：Session is not running"
        );
    }

    #[test]
    fn only_the_owner_takes_back_control_its_own_dead_connection_held() {
        let mut held_by_old_connection = session();
        held_by_old_connection.controller_connection_id = Some("old-connection".into());
        assert!(reclaim_wanted(
            "owner-1",
            "connection-1",
            &held_by_old_connection,
            "run-1"
        ));

        let mut released = session();
        released.controller_id = None;
        released.controller_connection_id = None;
        assert!(reclaim_wanted(
            "owner-1",
            "connection-1",
            &released,
            "run-1"
        ));

        assert!(
            !reclaim_wanted("owner-1", "connection-1", &session(), "run-1"),
            "already controlling on this connection"
        );
        let mut granted = session();
        granted.controller_id = Some("engineer-2".into());
        assert!(
            !reclaim_wanted("owner-1", "connection-1", &granted, "run-1"),
            "never take control another participant holds"
        );
        assert!(
            !reclaim_wanted("engineer-2", "connection-1", &released, "run-1"),
            "the Host lets only the owner reclaim"
        );
        assert!(!reclaim_wanted(
            "owner-1",
            "connection-1",
            &released,
            "previous-run"
        ));
        let mut exited = released;
        exited.status = SessionStatus::Exited;
        assert!(!reclaim_wanted("owner-1", "connection-1", &exited, "run-1"));
    }

    #[tokio::test]
    async fn a_reattached_tab_reclaims_once_per_connection_and_generation() {
        let connection = connection();
        let attachment = attachment();
        connection.attachments.lock_or_recover().insert(
            attachment_key("session-1", "run-1"),
            Arc::downgrade(&attachment),
        );
        assert!(
            connection.pending_reclaims().is_empty(),
            "this connection controls"
        );

        // The reconnected tab: the Host still names the dead connection.
        connection.state.lock_or_recover().sessions[0].controller_connection_id =
            Some("old-connection".into());
        let commands = connection.pending_reclaims();
        assert!(matches!(
            commands.as_slice(),
            [Command::ReclaimControl {
                control_generation: 7,
                ..
            }]
        ));
        assert!(connection.pending_reclaims().is_empty(), "sent once");

        // The late relay report clears the controller: a new generation.
        {
            let mut state = connection.state.lock_or_recover();
            state.sessions[0].controller_id = None;
            state.sessions[0].controller_connection_id = None;
            state.sessions[0].control_generation = 8;
        }
        assert_eq!(connection.pending_reclaims().len(), 1);

        connection.state.lock_or_recover().online = false;
        connection.state.lock_or_recover().sessions[0].control_generation = 9;
        assert!(
            connection.pending_reclaims().is_empty(),
            "offline sends nothing"
        );
    }

    #[test]
    fn a_tab_that_may_not_type_says_why() {
        use muxdock_ui::FooterTone;
        let me = ParticipantDto {
            participant_id: "owner-1".into(),
            project_id: "project-1".into(),
            nickname: "小明".into(),
            role: ParticipantRole::Engineer,
            revoked: false,
        };
        let other = ParticipantDto {
            participant_id: "engineer-2".into(),
            nickname: "小王".into(),
            ..me.clone()
        };
        let mut snapshot = ProjectSnapshot {
            online: true,
            participant: Some(me),
            participants: vec![other],
            sessions: vec![session()],
            ..ProjectSnapshot::default()
        };
        snapshot.sessions[0].controller_id = Some("engineer-2".into());
        let (text, tone) = watching_notice(&snapshot, "session-1").unwrap();
        assert!(
            text.starts_with("小王 正在操作") && text.contains("旁观"),
            "{text}"
        );
        assert_eq!(tone, FooterTone::Quiet);

        snapshot.sessions[0].controller_id = None;
        let (text, tone) = watching_notice(&snapshot, "session-1").unwrap();
        assert!(text.contains("取回") && text.contains("Enter"), "{text}");
        assert_eq!(tone, FooterTone::Warning);

        snapshot.sessions[0].owner_id = "engineer-2".into();
        let (text, _) = watching_notice(&snapshot, "session-1").unwrap();
        assert!(text.contains("申请控制"), "{text}");
    }

    #[test]
    fn reconnect_keeps_trying_once_a_minute_and_stops_only_on_rejection() {
        let delays: Vec<u64> = (0..10).map(|n| reconnect_delay(n).as_secs()).collect();
        assert_eq!(delays, [1, 2, 4, 8, 16, 30, 30, 30, 60, 60]);
        assert_eq!(reconnect_delay(u32::MAX).as_secs(), 60);
        for code in [
            ErrorCode::Unauthorized,
            ErrorCode::Forbidden,
            ErrorCode::NotFound,
        ] {
            assert!(credential_rejected(code));
        }
        for code in [
            ErrorCode::Unavailable,
            ErrorCode::Internal,
            ErrorCode::Draining,
        ] {
            assert!(!credential_rejected(code));
        }
    }

    fn recent() -> RecentProject {
        RecentProject {
            project_id: "project-1".into(),
            broker_url: "wss://relay.example/projects/v1/ws".into(),
            host_public_key: "public".into(),
            label: "Team".into(),
            credential_key: "keyring-reference".into(),
        }
    }
    fn attachment() -> Arc<Attachment> {
        Arc::new(Attachment {
            session_id: "session-1".into(),
            run_id: "run-1".into(),
            runtime: Mutex::new(None),
            sequence: Mutex::new(5),
            sync: Mutex::new(ScreenSync::Ready),
            closed: AtomicBool::new(false),
            changed: Notify::new(),
            resizes: Mutex::new(ResizeQueue::default()),
            motion: Mutex::default(),
        })
    }
    fn connection() -> Arc<ProjectConnection> {
        Arc::new(ProjectConnection {
            recent: recent(),
            state: Mutex::new(ProjectSnapshot {
                online: true,
                connection_id: Some("connection-1".into()),
                participant: Some(ParticipantDto {
                    participant_id: "owner-1".into(),
                    project_id: "project-1".into(),
                    nickname: "Engineer".into(),
                    role: ParticipantRole::Engineer,
                    revoked: false,
                }),
                sessions: vec![session()],
                ..ProjectSnapshot::default()
            }),
            handle: Mutex::new(None),
            attachments: Mutex::new(HashMap::new()),
            executor: tokio::runtime::Handle::current(),
            retry: Notify::new(),
            reclaims: Mutex::new(HashMap::new()),
            sent_operations: AtomicU64::new(0),
            reviving: Mutex::new(std::collections::HashSet::new()),
        })
    }
    #[test]
    fn transcript_answers_convert_for_session_connect() {
        use crate::relay_transcript::RelayRead;
        use muxdock_core::agent_dock::StatusHint;
        use muxdock_project_proto::api::{AgentStatusDto, TranscriptReadDto};
        let answer = |status, read| ApiResult::Transcript {
            binding: Some("abc".into()),
            status,
            input_idle_ms: Some(1200),
            read,
        };
        let reply = transcript_reply(answer(
            Some(AgentStatusDto::Busy),
            TranscriptReadDto::bytes(9, b"{\"a\":1}\n"),
        ))
        .unwrap();
        assert_eq!(reply.binding.as_deref(), Some("abc"));
        assert_eq!(reply.status, Some(StatusHint::Running));
        assert_eq!(reply.input_idle_ms, Some(1200));
        assert_eq!(
            reply.read,
            RelayRead::Bytes {
                file_len: 9,
                bytes: b"{\"a\":1}\n".to_vec()
            }
        );
        for (status, hint) in [
            (Some(AgentStatusDto::Waiting), Some(StatusHint::Waiting)),
            (Some(AgentStatusDto::Idle), Some(StatusHint::Idle)),
            (None, None),
        ] {
            let reply = transcript_reply(answer(status, TranscriptReadDto::Missing)).unwrap();
            assert_eq!(reply.status, hint);
        }
        for (read, expected) in [
            (TranscriptReadDto::Missing, RelayRead::Missing),
            (TranscriptReadDto::Unbound, RelayRead::Unbound),
            (TranscriptReadDto::BindingChanged, RelayRead::BindingChanged),
            (
                TranscriptReadDto::failed("disk"),
                RelayRead::Failed("disk".into()),
            ),
        ] {
            assert_eq!(transcript_reply(answer(None, read)).unwrap().read, expected);
        }
        let garbled = TranscriptReadDto::Bytes {
            file_len: 1,
            bytes_b64: "%%%%".into(),
        };
        assert!(matches!(
            transcript_reply(answer(None, garbled)).unwrap().read,
            RelayRead::Failed(_)
        ));
        assert!(transcript_reply(ApiResult::Ok).is_err());
    }

    #[tokio::test]
    async fn transcript_requests_go_only_to_hosts_that_answer_them() {
        use crate::relay_transcript::TranscriptQuery;
        let connection = connection();
        assert!(!connection.transcript_read_supported());
        assert_eq!(
            connection
                .read_transcript("session-1", "run-1", TranscriptQuery::status())
                .await,
            Err("this Host cannot read transcripts".to_owned())
        );
        connection.state.lock_or_recover().transcript_read = true;
        assert!(connection.transcript_read_supported());
        // Sent now; with no relay connection it fails there.
        assert_eq!(
            connection
                .read_transcript("session-1", "run-1", TranscriptQuery::status())
                .await,
            Err("shared project disconnected".to_owned())
        );
    }

    #[test]
    fn input_requires_online_exact_run_controller_and_running_state() {
        let mut session = session();
        assert!(input_allowed(
            true,
            "owner-1",
            &session,
            "run-1",
            "connection-1"
        ));
        assert!(!input_allowed(
            false,
            "owner-1",
            &session,
            "run-1",
            "connection-1"
        ));
        assert!(!input_allowed(
            true,
            "observer",
            &session,
            "run-1",
            "connection-1"
        ));
        assert!(!input_allowed(
            true,
            "owner-1",
            &session,
            "previous-run",
            "connection-1"
        ));
        assert!(!input_allowed(
            true,
            "owner-1",
            &session,
            "run-1",
            "previous-connection"
        ));
        session.status = SessionStatus::Exited;
        assert!(!input_allowed(
            true,
            "owner-1",
            &session,
            "run-1",
            "connection-1"
        ));
    }
    #[tokio::test]
    async fn old_run_and_closed_tabs_cannot_send_input_after_catalog_changes() {
        let connection = connection();
        let attachment = attachment();
        assert_eq!(connection.input_generation(&attachment), Some(7));
        connection.state.lock_or_recover().sessions[0].run_id = "new-run".into();
        assert_eq!(connection.input_generation(&attachment), None);
        connection.state.lock_or_recover().sessions[0].run_id = "run-1".into();
        attachment.closed.store(true, Ordering::SeqCst);
        assert_eq!(connection.input_generation(&attachment), None);
        let mut writer = ProjectWriter {
            connection: Arc::downgrade(&connection),
            attachment,
        };
        assert_eq!(
            writer.write(b"dangerous stale input").unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
    }
    #[tokio::test]
    async fn missing_screen_retries_the_same_run_without_input_or_duplicate_requests() {
        let connection = connection();
        let attachment = attachment();
        let tab = ProjectTerminal {
            connection: Arc::clone(&connection),
            attachment: Arc::clone(&attachment),
        };
        connection.attachments.lock_or_recover().insert(
            attachment_key("session-1", "run-1"),
            Arc::downgrade(&attachment),
        );
        *attachment.sync.lock_or_recover() = ScreenSync::Waiting;
        assert!(tab.suffix().contains("同步中"));
        assert!(!tab.watching());
        assert!(!tab.can_input());
        connection.state.lock_or_recover().sessions[0].controller_connection_id = None;
        assert!(connection.pending_reclaims().is_empty());
        assert!(matches!(
            attachment.begin_retry("connection-1"),
            Some(Command::Attach { session_id, run_id }) if session_id == "session-1" && run_id == "run-1"
        ));
        assert!(attachment.begin_retry("connection-1").is_none());
        attachment.fail_retry("connection-1", "快照不可用".into());
        assert!(tab.suffix().contains("同步失败"));
        let text = tab.notice().unwrap().0;
        assert!(text.contains("快照不可用") && text.contains("Enter"));
        assert!(attachment.begin_retry("connection-2").is_some());
        attachment.fail_retry("connection-1", "late".into());
        assert!(tab.suffix().contains("同步中"));
        *attachment.sync.lock_or_recover() = ScreenSync::Ready;
        attachment.fail_retry("connection-2", "late".into());
        assert!(attachment.begin_retry("connection-2").is_none());
        assert_eq!(connection.pending_reclaims().len(), 1);
        assert!(tab.watching());
        assert!(tab.suffix().contains("待取回控制"));
        connection.state.lock_or_recover().sessions[0].controller_id = Some("other".into());
        assert!(tab.suffix().contains("旁观"));
        assert!(!tab.can_input());
        drop(tab);
        assert!(attachment.begin_retry("connection-2").is_none());
    }

    #[tokio::test]
    async fn sequence_gap_invalidates_attachment_and_closing_detaches_only_that_run() {
        let connection = connection();
        let attachment = attachment();
        let key = attachment_key("session-1", "run-1");
        connection
            .attachments
            .lock_or_recover()
            .insert(key.clone(), Arc::downgrade(&attachment));
        assert!(
            connection
                .apply_terminal("session-1", "run-1", 7, |_| {})
                .is_err()
        );
        assert!(!attachment.ready());
        assert_eq!(*attachment.sequence.lock_or_recover(), 5);
        let terminal = ProjectTerminal {
            connection: Arc::clone(&connection),
            attachment: Arc::clone(&attachment),
        };
        let sent = SentOperation {
            connection_id: "connection-1".into(),
            sequence: 0,
        };
        record_terminal_outcome(
            &mut connection.state.lock_or_recover(),
            &key,
            &sent,
            Some("refused".into()),
            Instant::now(),
        );
        drop(terminal);
        assert!(connection.attachments.lock_or_recover().get(&key).is_none());
        assert!(connection.snapshot().terminal_errors.is_empty());
        assert!(attachment.closed.load(Ordering::SeqCst));
        assert_eq!(
            connection.snapshot().sessions[0].status,
            SessionStatus::Running
        );
    }
    #[tokio::test]
    async fn same_run_on_a_renewed_connection_needs_a_fresh_attachment() {
        let tab = ProjectTerminal {
            connection: connection(),
            attachment: attachment(),
        };
        let renewed = connection();
        assert_eq!(
            tab.connection.recent.credential_key,
            renewed.recent.credential_key
        );
        assert!(tab.attached_to(&tab.connection, &session()));
        assert!(!tab.attached_to(&renewed, &session()));
    }

    fn saved_device() -> Credentials {
        Credentials {
            device_secret: "original-device".into(),
            participant_secret: "old".into(),
            nickname: "Original".into(),
        }
    }

    fn admitted(secret: &str) -> ApiResult {
        ApiResult::Authenticated {
            participant: ParticipantDto {
                participant_id: "owner-1".into(),
                project_id: "project-1".into(),
                nickname: "Engineer".into(),
                role: ParticipantRole::Engineer,
                revoked: false,
            },
            participant_secret: secret.into(),
            upload_max_bytes: 123,
            transcript_read: true,
        }
    }

    fn refusal(code: ErrorCode) -> ApiError {
        ApiError {
            code,
            message: "refused".into(),
        }
    }

    #[tokio::test]
    async fn interrupted_first_join_needs_an_explicit_invite_and_reuses_the_saved_key() {
        let mut device = saved_device();
        device.participant_secret.clear();
        let recent = authenticate_project("project-1", &mut device, None, |_| {
            std::future::ready(Ok(admitted("unexpected")))
        })
        .await;
        assert_eq!(recent.err().as_deref(), Some(REJOIN_HINT));
        let invite = Some(("invite".into(), "Engineer".into()));
        authenticate_project("project-1", &mut device, invite, |command| {
            assert!(matches!(command, Command::JoinProject { .. }));
            std::future::ready(Ok(admitted("new")))
        })
        .await
        .unwrap();
        assert_eq!(device.device_secret, "original-device");
        assert_eq!(device.participant_secret, "new");
    }

    #[tokio::test]
    async fn explicit_invite_renews_expired_device_and_next_reconnect_skips_invite() {
        let mut device = saved_device();
        let invite = ("new invite".into(), "Engineer".into());
        let mut calls = 0;
        let snapshot =
            authenticate_project("project-1", &mut device, Some(invite.clone()), |command| {
                calls += 1;
                std::future::ready(match command {
                    Command::Reconnect {
                        project_id,
                        participant_secret,
                    } if calls == 1 => {
                        assert_eq!(project_id, "project-1");
                        assert_eq!(participant_secret, "old");
                        Err(refusal(ErrorCode::Unauthorized))
                    }
                    Command::JoinProject {
                        project_id,
                        nickname,
                        invite_secret,
                    } if calls == 2 => {
                        assert_eq!(project_id, "project-1");
                        assert_eq!((invite_secret, nickname), invite);
                        Ok(admitted("renewed"))
                    }
                    _ => Err(refusal(ErrorCode::Forbidden)),
                })
            })
            .await
            .unwrap();
        assert_eq!(calls, 2);
        assert_eq!(snapshot.participant.unwrap().participant_id, "owner-1");
        assert_eq!(device.device_secret, "original-device");
        assert_eq!(device.nickname, "Engineer");
        assert_eq!(device.participant_secret, "renewed");
        authenticate_project("project-1", &mut device, Some(invite), |command| {
            assert!(matches!(command, Command::Reconnect {participant_secret, ..} if participant_secret == "renewed"));
            std::future::ready(Ok(admitted("renewed")))
        }).await.unwrap();
    }

    #[tokio::test]
    async fn recent_or_non_authentication_error_never_redeems_an_invitation() {
        for code in [
            ErrorCode::Unauthorized,
            ErrorCode::Forbidden,
            ErrorCode::NotFound,
            ErrorCode::Unavailable,
        ] {
            let mut device = saved_device();
            let invite =
                (code != ErrorCode::Unauthorized).then(|| ("unused".into(), "Engineer".into()));
            let result = authenticate_project("project-1", &mut device, invite, |command| {
                assert!(matches!(command, Command::Reconnect { .. }));
                std::future::ready(Err(refusal(code)))
            })
            .await;
            assert_eq!(
                result.err().as_deref(),
                Some(if code == ErrorCode::Unauthorized {
                    REJOIN_HINT
                } else {
                    "refused"
                })
            );
            assert_eq!(device.participant_secret, "old");
        }
    }

    #[tokio::test]
    async fn rejected_or_invalid_readmission_preserves_saved_identity() {
        let mut wrong_project = admitted("invalid");
        if let ApiResult::Authenticated { participant, .. } = &mut wrong_project {
            participant.project_id = "another-project".into();
        }
        for reply in [
            Err(refusal(ErrorCode::Forbidden)),
            Err(refusal(ErrorCode::Unauthorized)),
            Ok(wrong_project),
            Ok(admitted("")),
            Ok(ApiResult::Ok),
        ] {
            let mut device = saved_device();
            let mut once = Some(reply);
            let invite = Some(("new invite".into(), "Engineer".into()));
            let result = authenticate_project("project-1", &mut device, invite, |command| {
                std::future::ready(match command {
                    Command::Reconnect { .. } => Err(refusal(ErrorCode::Unauthorized)),
                    Command::JoinProject { .. } => once.take().unwrap(),
                    _ => Err(refusal(ErrorCode::Forbidden)),
                })
            })
            .await;
            assert!(result.is_err());
            assert!(once.is_none());
            assert_eq!(device.device_secret, "original-device");
            assert_eq!(device.participant_secret, "old");
            assert_eq!(device.nickname, "Original");
        }
    }

    #[test]
    fn persisted_recent_metadata_never_contains_device_or_participant_secrets() {
        let key = KeyPair::generate().unwrap();
        let credentials = Credentials {
            device_secret: STANDARD.encode(key.secret_bytes().as_ref()),
            participant_secret: "77".repeat(32),
            nickname: "Engineer".into(),
        };
        let secrets = muxdock_platform::InMemorySecretStore::new();
        let recent = recent();
        save_credentials(&secrets, &recent, &credentials).unwrap();
        let saved = secrets.get(&recent.credential_key).unwrap().unwrap();
        let restored: Credentials = serde_json::from_str(&saved).unwrap();
        assert_eq!(
            key_from_credentials(&restored).unwrap().public_key_hex(),
            key.public_key_hex()
        );
        assert_eq!(restored.participant_secret, credentials.participant_secret);
        let ordinary_json = serde_json::to_string(&recent).unwrap();
        assert!(!ordinary_json.contains(&credentials.device_secret));
        assert!(!ordinary_json.contains(&credentials.participant_secret));
    }

    #[tokio::test]
    async fn starting_attachment_retries_only_same_read_only_session_and_run() {
        let mut commands = Vec::new();
        attach_when_ready(
            "session-original",
            "run-original",
            4,
            Duration::ZERO,
            |command| {
                commands.push(command);
                std::future::ready(if commands.len() < 3 {
                    Err(ApiError {
                        code: ErrorCode::Unavailable,
                        message: "runner preparing".into(),
                    })
                } else {
                    Ok(ApiResult::Ok)
                })
            },
        )
        .await
        .unwrap();
        assert_eq!(commands.len(), 3);
        assert!(commands.iter().all(|command| matches!(command, Command::Attach { session_id, run_id } if session_id == "session-original" && run_id == "run-original")));
    }

    #[tokio::test]
    async fn attach_retry_is_bounded_and_never_retries_wrong_run_or_forbidden_access() {
        for (code, expected) in [
            (ErrorCode::Unavailable, 3),
            (ErrorCode::Internal, 1),
            (ErrorCode::Conflict, 1),
            (ErrorCode::Forbidden, 1),
        ] {
            let mut attempts = 0;
            let result = attach_when_ready("session-1", "run-1", 3, Duration::ZERO, |_| {
                attempts += 1;
                std::future::ready(Err(ApiError {
                    code,
                    message: "not ready or not authorized".into(),
                }))
            })
            .await;
            assert!(result.is_err());
            assert_eq!(attempts, expected);
        }
    }

    #[tokio::test]
    async fn server_paths_never_gain_local_or_ssh_authority_and_terminal_status_uses_host_state() {
        use crate::session::{DockTarget, SessionActivity, TerminalSession};
        use muxdock_core::{
            agent::AgentAdapter,
            tool::ToolKind,
            vt::{ScreenBuffer, ScreenSize},
        };
        let connection = connection();
        let runtime = TerminalRuntime::new(Arc::new(Mutex::new(ScreenBuffer::new(ScreenSize {
            cols: 80,
            rows: 24,
        }))));
        let attached = Attached {
            connection: Arc::clone(&connection),
            attachment: attachment(),
            runtime: Arc::clone(&runtime),
            session: session(),
        };
        let mut terminal = TerminalSession {
            screen: runtime.screen(),
            terminal_runtime: runtime,
            writer: Arc::new(Mutex::new(Box::new(io::sink()))),
            profile_id: String::new(),
            profile_name: "Server task".into(),
            tool: ToolKind::ClaudeCode,
            cwd: "C:\\private-client-directory".into(),
            program: "shared-project".into(),
            adapter: Arc::new(Mutex::new(AgentAdapter::Shell)),
            pty: None,
            exited: Arc::new(AtomicBool::new(false)),
            exit_watch_armed: true,
            session_entry_id: Some("server-native-id".into()),
            dock_target: DockTarget::Local,
            started_at: std::time::SystemTime::now(),
            activity: Arc::new(SessionActivity::default()),
            exit_state: None,
            relaunch: None,
            live_share: None,
            live_share_connecting: false,
            join_share: None,
            project_share: Some(ProjectTerminal::new(&attached)),
        };
        // Even incorrectly copied Local/SSH metadata cannot restore the old
        // file-open/preview/upload authority for a project-owned terminal.
        assert!(!terminal.client_file_operations_allowed());
        assert!(crate::link_target_for(&terminal).is_none());
        assert!(!crate::MuxDockApp::schedule_capable(&terminal));
        let reason = crate::MuxDockApp::schedule_unavailable_reason(&terminal).unwrap();
        assert_eq!(
            muxdock_ui::i18n::translate(
                muxdock_core::settings::UiLanguage::SimplifiedChinese,
                reason
            ),
            "共享工程标签页暂不支持定时任务"
        );
        terminal.dock_target = DockTarget::Ssh {
            host_arg: "not-an-authorized-ssh-target".into(),
            port: None,
            project_path: "/server/project".into(),
        };
        assert!(crate::link_target_for(&terminal).is_none());
        let project = terminal.project_share.as_ref().unwrap();
        // A refused keystroke speaks in this tab's footer, never in the title.
        assert_eq!(project.suffix(), " [共享·控制]");
        record_terminal_outcome(
            &mut connection.state.lock_or_recover(),
            &attachment_key("session-1", "run-1"),
            &SentOperation {
                connection_id: "connection-1".into(),
                sequence: 0,
            },
            Some("输入控制刚刚变更，主机没有执行这次输入".into()),
            Instant::now(),
        );
        assert_eq!(project.suffix(), " [共享·控制]");
        assert_eq!(
            project.notice().map(|(text, _)| text).as_deref(),
            Some("输入控制刚刚变更，主机没有执行这次输入")
        );
        for (status, expected) in [
            (SessionStatus::Starting, "准备中"),
            (SessionStatus::Exited, "已结束"),
            (SessionStatus::Interrupted, "已中断"),
        ] {
            connection.state.lock_or_recover().sessions[0].status = status;
            assert!(project.suffix().contains(expected));
        }
        connection.state.lock_or_recover().sessions[0].run_id = "replacement-run".into();
        assert!(project.suffix().contains("旧运行"));
        // A shared-project tab offers no Live Share item: its session runs on
        // the Host, so there is nothing here to share.
        assert!(matches!(
            crate::live_share_menu_state(&terminal),
            crate::LiveShareMenuState::NotShareable
        ));
        let items = crate::terminal_context_menu_items(
            0,
            false,
            muxdock_platform::WINDOWS_HINTS,
            crate::live_share_menu_state(&terminal),
            None,
        );
        assert!(
            !items
                .iter()
                .any(|item| matches!(item.on_activate, crate::Message::LiveShareStart(_)))
        );
        // Enter marks the session as continuing, once; the footer says so.
        assert!(connection.begin_revive("session-1"));
        assert!(!connection.begin_revive("session-1"));
        assert_eq!(
            project.notice().map(|(text, _)| text).as_deref(),
            Some("正在继续这个会话…")
        );
        connection.end_revive("session-1");
        assert_ne!(
            project.notice().map(|(text, _)| text).as_deref(),
            Some("正在继续这个会话…")
        );
        terminal.project_share = None;
        assert!(terminal.client_file_operations_allowed());
        assert!(matches!(
            crate::link_target_for(&terminal),
            Some(muxdock_core::pathlink::LinkTarget::Remote { .. })
        ));
    }

    #[tokio::test]
    async fn compressed_bootstrap_restores_partial_parser_and_orders_output_resize_and_reconnect() {
        use muxdock_core::vt::{ScreenBuffer, ScreenSize};
        use muxdock_project_proto::snapshot::SnapshotPayload;
        let source = TerminalRuntime::new(Arc::new(Mutex::new(ScreenBuffer::new(ScreenSize {
            cols: 10,
            rows: 3,
        }))));
        let (sender, _receiver) = tokio::sync::mpsc::channel(8);
        let generation = source.attach_host_share(sender).unwrap();
        source.feed_output(b"abc\x1b[2;");
        let (base, encoded) = source.encode_snapshot_for_share(generation).unwrap();
        let bootstrap = muxdock_share_proto::snapshot_codec::decode_snapshot(
            encoded.compressed_bytes(),
            encoded.descriptor(),
        )
        .unwrap();
        let payload = SnapshotPayload::encode(&bootstrap).unwrap();
        let connection = connection();
        let attachment = attachment();
        *attachment.sync.lock_or_recover() = ScreenSync::Waiting;
        connection.attachments.lock_or_recover().insert(
            attachment_key("session-1", "run-1"),
            Arc::downgrade(&attachment),
        );
        let event = Event::TerminalBootstrap {
            session_id: "session-1".into(),
            run_id: "run-1".into(),
            snapshot: payload,
        };
        connection.apply_event(event.clone()).unwrap();
        let runtime = attachment.runtime.lock_or_recover().clone().unwrap();
        connection
            .apply_event(Event::TerminalOutput {
                session_id: "session-1".into(),
                run_id: "run-1".into(),
                terminal_seq: base.get() + 1,
                bytes: b"3H@".to_vec(),
            })
            .unwrap();
        assert_eq!(runtime.screen().lock_or_recover().cell(1, 2).ch, '@');
        connection
            .apply_event(Event::TerminalResized {
                session_id: "session-1".into(),
                run_id: "run-1".into(),
                terminal_seq: base.get() + 2,
                cols: 14,
                rows: 5,
            })
            .unwrap();
        assert_eq!(
            runtime.screen().lock_or_recover().size(),
            ScreenSize { cols: 14, rows: 5 }
        );
        *attachment.sync.lock_or_recover() = ScreenSync::Failed("bootstrap unavailable".into());
        assert!(attachment.begin_retry("connection-1").is_some());
        assert_eq!(connection.input_generation(&attachment), None);
        connection.apply_event(event).unwrap();
        assert_eq!(connection.input_generation(&attachment), Some(7));
        assert!(Arc::ptr_eq(
            &runtime,
            attachment.runtime.lock_or_recover().as_ref().unwrap()
        ));
        assert_eq!(
            runtime.screen().lock_or_recover().size(),
            ScreenSize { cols: 10, rows: 3 }
        );
        assert_eq!(*attachment.sequence.lock_or_recover(), base.get());
    }
}
