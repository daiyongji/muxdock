use std::{
    collections::{HashMap, HashSet, VecDeque},
    fmt, fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};

use futures_util::{SinkExt, StreamExt};
use muxdock_core::{
    agent_dock::{GitInfo, SessionUsage, StatusHint, SubscriptionUsage, WorktreeInfo},
    pathlink::{Token, TokenKind},
    profile::TargetKind,
    settings::Settings,
};
use muxdock_share_proto::{
    ATTACHMENT_CREDIT_MAX_CHUNKS, ATTACHMENT_MAX_BYTES, BULK_CHUNK_MAX_BYTES,
    FILE_FETCH_TEXT_MAX_BYTES, INVITE_MAX_BYTES, SHARE_PROTOCOL_VERSION, VIEWER_INPUT_MAX_BYTES,
    bootstrap::{
        ActiveTerminalStream, SequencedTerminalEvent, SnapshotBoundary, TerminalEventKind,
    },
    control::{ClientPresence, ControlFrameV1, JoinerPhase},
    error::{AttachmentAbortReason, ProtocolErrorCode, RoomCloseReason},
    ids::{
        ClientId, HostResumeToken, JoinToken, RequestId, RoomKey, SessionId, SnapshotId, TransferId,
    },
    invite::{BrokerUrlPolicy, Invite, parse_broker_url},
    output_codec::{OutputDecoderV1, OutputEncoderV1},
    payload::{
        AgentStatusV1, AttachmentKindV1, AttachmentResultV1, FileFetchKindV1, FileFetchResponseV1,
        RouteMetadataV1, SealedPayloadV1, SealedRoute, SenderId, SessionGitInfoV1,
        SessionMetadataV1, SessionSubscriptionUsageV1, SessionTargetKindV1, SessionUsageV1,
        SessionWorktreeInfoV1, TRANSCRIPT_REASON_MAX_BYTES, TerminalSeq, TranscriptReadV1,
        TranscriptRequestV1, TranscriptResponseV1,
    },
    sealed::{self, Recipient, SequenceTracker},
    snapshot_codec::{
        EncodedSnapshotV1, SnapshotDescriptorV1, SnapshotReassemblerV1, decode_snapshot,
    },
};
use sha2::{Digest, Sha256};
use tokio::{
    net::TcpStream,
    sync::{mpsc, oneshot},
    time::{self, Instant as TokioInstant},
};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream, connect_async_with_config,
    tungstenite::{self, Message},
};
use url::Url;
use zeroize::Zeroizing;

use crate::{
    ingest::{self, IngestItem, Resolution},
    ingest_exec,
    relay_transcript::{
        HostTranscriptSource, LIVE_SHARE_CHUNK_BYTES, RelayRead, TranscriptQuery, TranscriptReply,
    },
    session::{DockTarget, SessionActivity, TerminalRuntime},
    session_connect::{ReadError, TranscriptLocation},
};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
// `Duration::from_mins` is not available on the workspace MSRV.
#[allow(clippy::duration_suboptimal_units)]
const BOOTSTRAP_TIMEOUT: Duration = Duration::from_secs(60);
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(20);
/// Silence from the relay after which a share counts as disconnected: two
/// missed pongs. After a network change or sleep the socket can stay
/// half-open, with pings still accepted by the local send buffer and nothing
/// coming back (ADR-0236; ADR-0230 did the same for shared projects).
const LIVENESS_TIMEOUT: Duration = Duration::from_secs(45);
const RECONNECT_BASE_DELAY: Duration = Duration::from_secs(1);
const RECONNECT_MAX_DELAY: Duration = Duration::from_secs(15);
pub const HOST_TERMINAL_QUEUE_FRAMES: usize = 256;
const HOST_COMMAND_QUEUE_FRAMES: usize = 8;
const JOINER_INPUT_QUEUE_FRAMES: usize = 256;
const JOINER_COMMAND_QUEUE_FRAMES: usize = 4;
/// Session Connect transcript requests one viewer keeps queued or awaiting
/// an answer (ADR-0287). The status poll and a range read need two.
const JOINER_TRANSCRIPT_MAX_OUTSTANDING: usize = 8;
/// Transcript reads the host runs at once for one viewer; more are answered
/// "busy" (ADR-0287).
const HOST_TRANSCRIPT_READS_PER_JOINER: usize = 2;
/// A viewer that asked for the transcript this recently keeps the shared
/// session's status polled (ADR-0287).
const TRANSCRIPT_WANTED_FOR: Duration = Duration::from_secs(30);
const INVITE_LABEL_MAX_BYTES: usize = 128;
const ATTACHMENT_NAME_MAX_BYTES: usize = 255;
const RESULT_REFERENCE_MAX_BYTES: usize = 4096;
const JOINER_ATTACHMENT_BATCH_MAX: usize = 16;
const JOINER_ATTACHMENT_QUEUE_MAX_ITEMS: usize = 32;
const JOINER_ATTACHMENT_QUEUE_MAX_BYTES: usize = 200 * 1024 * 1024;
const BROWSER_INVITE_CARRIER_MAX_BYTES: usize = INVITE_MAX_BYTES * 3 + 256;
const BROWSER_LIVE_REMOTE_HOST: &str = "share.muxdock.com";

static JOIN_METADATA_DIRTY: AtomicBool = AtomicBool::new(false);

type HostSocket = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// Validated process-lifetime host sharing configuration.
#[derive(Clone)]
pub struct HostShareConfig {
    broker: Url,
    policy: BrokerUrlPolicy,
}

impl fmt::Debug for HostShareConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HostShareConfig")
            .field("broker", &self.broker)
            .field("policy", &self.policy)
            .finish()
    }
}

impl HostShareConfig {
    pub fn from_settings(settings: &Settings) -> Result<Option<Self>, String> {
        let Some(endpoint) = settings.live_share_broker_url.as_deref() else {
            return Ok(None);
        };
        let policy = broker_policy_from_settings(settings);
        Self::from_endpoint(endpoint, policy).map(Some)
    }

    pub fn from_endpoint(endpoint: &str, policy: BrokerUrlPolicy) -> Result<Self, String> {
        let broker = parse_broker_url(endpoint.trim(), policy)
            .map_err(|error| format!("Live Share server URL is invalid: {error}"))?;
        Ok(Self { broker, policy })
    }

    #[must_use]
    pub fn endpoint(&self) -> &str {
        self.broker.as_str()
    }

    #[cfg(test)]
    fn loopback(endpoint: &str) -> Result<Self, String> {
        let policy = BrokerUrlPolicy::LoopbackDevelopment;
        let broker = parse_broker_url(endpoint, policy).map_err(|error| error.to_string())?;
        Ok(Self { broker, policy })
    }
}

#[must_use]
pub fn broker_policy_from_settings(settings: &Settings) -> BrokerUrlPolicy {
    if settings
        .live_share_transport_policy
        .allows_insecure_loopback()
    {
        BrokerUrlPolicy::LoopbackDevelopment
    } else {
        BrokerUrlPolicy::Production
    }
}

/// Read a non-secret display label from a complete invite without retaining
/// any of its bearer material.
#[must_use]
pub fn invite_broker_label(policy: BrokerUrlPolicy, invite_text: &str) -> Option<String> {
    let invite = Invite::parse_with_policy(invite_text.trim(), policy).ok()?;
    let broker = invite.broker_request_url();
    let host = broker.host_str()?;
    Some(
        broker
            .port()
            .map_or_else(|| host.to_owned(), |port| format!("{host}:{port}")),
    )
}

/// Normalize either a canonical `muxdock://join` invite or the official HTTPS
/// browser carrier into a canonical invite suitable for joining and secure
/// local storage.
///
/// Browser carriers are deliberately stricter than generic URLs: the host,
/// path, and fragment shape are fixed; bearer material may appear only in the
/// single `invite` fragment field; and the enclosed invite must use production
/// transport even when loopback development is enabled for raw invites.
///
/// # Errors
///
/// Returns a redacted user-facing error for malformed, oversized, lookalike,
/// query-carried, duplicate-field, or policy-invalid input.
pub fn canonical_live_share_invite_text(
    policy: BrokerUrlPolicy,
    input: &str,
) -> Result<String, String> {
    let input = input.trim();
    if input.len() > BROWSER_INVITE_CARRIER_MAX_BYTES {
        return Err("Live Share invite or browser link is too long.".to_owned());
    }

    match Invite::parse_with_policy(input, policy) {
        Ok(invite) => {
            return Ok(invite.to_invite_string().expose_secret().to_owned());
        }
        Err(error) if input.starts_with("muxdock:") => {
            return Err(format!("Live Share invite is invalid: {error}"));
        }
        Err(_) => {}
    }

    let carrier = Url::parse(input)
        .map_err(|_| "Live Share browser link is invalid or incomplete.".to_owned())?;
    if carrier.scheme() != "https"
        || carrier.host_str() != Some(BROWSER_LIVE_REMOTE_HOST)
        || carrier.path() != "/"
        || carrier.port().is_some()
        || !carrier.username().is_empty()
        || carrier.password().is_some()
        || carrier.query().is_some()
    {
        return Err("Live Share browser link is invalid or incomplete.".to_owned());
    }

    let fragment = carrier
        .fragment()
        .ok_or_else(|| "Live Share browser link is invalid or incomplete.".to_owned())?;
    let mut encoded_invite = None;
    for (key, value) in url::form_urlencoded::parse(fragment.as_bytes()) {
        if key != "invite" || value.is_empty() || encoded_invite.is_some() {
            return Err("Live Share browser link is invalid or incomplete.".to_owned());
        }
        encoded_invite = Some(Zeroizing::new(value.into_owned()));
    }
    let encoded_invite = encoded_invite
        .ok_or_else(|| "Live Share browser link is invalid or incomplete.".to_owned())?;
    let invite = Invite::parse_with_policy(&encoded_invite, BrokerUrlPolicy::Production)
        .map_err(|_| "Live Share browser link contains an invalid invite.".to_owned())?;
    Ok(invite.to_invite_string().expose_secret().to_owned())
}

/// A fixed production invite for relay controllers built in tests.
#[cfg(test)]
#[allow(clippy::expect_used)]
fn test_relay_invite() -> Invite {
    Invite::new(
        Url::parse("wss://broker.example.com/ws").expect("test broker URL is valid"),
        SessionId::from_bytes([0x41; 16]),
        JoinToken::from_bytes([0x42; 32]),
        RoomKey::from_bytes([0x43; 32]),
        None,
        BrokerUrlPolicy::Production,
    )
    .expect("test relay invite is valid")
}

fn clipboard_live_share_text(invite: &Invite) -> String {
    let encoded = invite.to_invite_string();
    if invite.broker_request_url().scheme() != "wss" {
        return encoded.expose_secret().to_owned();
    }

    let mut fragment = url::form_urlencoded::Serializer::new(String::new());
    fragment.append_pair("invite", encoded.expose_secret());
    format!("https://{BROWSER_LIVE_REMOTE_HOST}/#{}", fragment.finish())
}

/// Result of checking a saved invite without joining its room.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LiveShareProbeResult {
    Available,
    Unavailable(String),
    Unknown(String),
}

/// Non-secret state used by tab labels and terminal menu decisions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostShareDisplay {
    pub phase: HostSharePhase,
    pub viewer_count: usize,
    pub active_viewer_count: usize,
    pub attachment: Option<LiveShareAttachmentDisplay>,
    /// Most recent attachment failure, retained while a later queued item is
    /// active so a fast queue cannot hide which file failed.
    pub last_attachment_error: Option<String>,
    pub file_fetch: Option<LiveShareFileFetchDisplay>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostSharePhase {
    Active,
    Reconnecting { attempt: u32, reason: String },
    Ended(String),
}

struct HostShareStatus {
    invite: Option<Invite>,
    viewer_count: usize,
    active_viewer_count: usize,
    phase: HostSharePhase,
    attachment: Option<LiveShareAttachmentDisplay>,
    last_attachment_error: Option<String>,
    /// When `attachment` completed or failed; see [`shown_attachment`].
    attachment_settled_at: Option<std::time::Instant>,
    file_fetch: Option<LiveShareFileFetchDisplay>,
}

impl HostShareStatus {
    fn display(&self) -> HostShareDisplay {
        HostShareDisplay {
            phase: self.phase.clone(),
            viewer_count: self.viewer_count,
            active_viewer_count: self.active_viewer_count,
            attachment: shown_attachment(
                self.attachment.as_ref(),
                self.attachment_settled_at,
                std::time::Instant::now(),
            ),
            last_attachment_error: self.last_attachment_error.clone(),
            file_fetch: self.file_fetch.clone(),
        }
    }
}

struct HostShareControllerInner {
    command: mpsc::Sender<HostCommand>,
    sid: SessionId,
    terminal: Arc<TerminalRuntime>,
    generation: u64,
    status: Arc<Mutex<HostShareStatus>>,
    metadata: Arc<Mutex<SessionMetadataV1>>,
    transcript: Arc<Mutex<HostTranscriptState>>,
}

/// What the share loop answers viewers' transcript requests from
/// (Session Connect, ADR-0287). The app pushes the source; the loop never
/// reaches into app state.
#[derive(Default)]
struct HostTranscriptState {
    source: HostTranscriptSource,
    /// When a viewer last asked.
    last_request: Option<std::time::Instant>,
    /// Tests hold requests unanswered to see them fail on reconnect.
    #[cfg(test)]
    hold_answers: bool,
}

impl HostTranscriptState {
    #[cfg(test)]
    const fn holds_answers(&self) -> bool {
        self.hold_answers
    }

    #[cfg(not(test))]
    #[allow(clippy::unused_self)]
    const fn holds_answers(&self) -> bool {
        false
    }
}

impl Drop for HostShareControllerInner {
    fn drop(&mut self) {
        // A closed tab or a quitting app keeps the link (ADR-0293); only
        // `HostShareController::stop` closes the room.
        let _queued = self.command.try_send(HostCommand::Leave);
        self.terminal.detach_host_share(self.generation);
    }
}

/// Cloneable UI handle. Debug formatting never exposes invite bearer material.
#[derive(Clone)]
pub struct HostShareController {
    inner: Arc<HostShareControllerInner>,
}

impl fmt::Debug for HostShareController {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HostShareController")
            .field("generation", &self.inner.generation)
            .field("status", &"<redacted>")
            .finish()
    }
}

impl HostShareController {
    pub fn display(&self) -> HostShareDisplay {
        self.inner.status.lock().map_or_else(
            |_| ended_display("sharing state is unavailable"),
            |status| status.display(),
        )
    }

    #[cfg(test)]
    pub fn invite_text(&self) -> Result<String, String> {
        let encoded = {
            let status = self
                .inner
                .status
                .lock()
                .map_err(|_| "sharing state is unavailable".to_owned())?;
            status
                .invite
                .as_ref()
                .ok_or_else(|| "sharing invite is unavailable".to_owned())?
                .to_invite_string()
        };
        Ok(encoded.expose_secret().to_owned())
    }

    /// Render the default value copied for a shared session. Public WSS rooms
    /// use the HTTPS Browser Live Remote carrier; explicit loopback development
    /// rooms retain their canonical raw invite because the public HTTPS page
    /// cannot connect to an insecure loopback WebSocket.
    pub fn clipboard_text(&self) -> Result<String, String> {
        let copied = {
            let status = self
                .inner
                .status
                .lock()
                .map_err(|_| "sharing state is unavailable".to_owned())?;
            let invite = status
                .invite
                .as_ref()
                .ok_or_else(|| "sharing invite is unavailable".to_owned())?;
            let copied = clipboard_live_share_text(invite);
            drop(status);
            copied
        };
        Ok(copied)
    }

    pub fn revoke_invite(&self) -> Result<(), String> {
        self.inner
            .command
            .try_send(HostCommand::RotateInvite)
            .map_err(|_| "sharing command queue is unavailable".to_owned())
    }

    /// End the share for good: the relay closes the room and the saved link
    /// is forgotten. Dropping the controller instead leaves the room
    /// suspended (ADR-0293).
    pub fn stop(&self) {
        let _queued = self.inner.command.try_send(HostCommand::Stop);
    }

    /// The relay's id for this share's room.
    #[must_use]
    pub fn room_id(&self) -> SessionId {
        self.inner.sid
    }

    /// Replace what the share loop answers transcript requests from
    /// (Session Connect, ADR-0287).
    pub fn set_transcript_source(&self, source: HostTranscriptSource) {
        if let Ok(mut state) = self.inner.transcript.lock()
            && state.source != source
        {
            state.source = source;
        }
    }

    /// A viewer asked for the transcript recently, so the app keeps the
    /// shared session's status fresh with no Agent Dock visible.
    #[must_use]
    pub fn transcript_wanted(&self) -> bool {
        self.inner.transcript.lock().is_ok_and(|state| {
            state
                .last_request
                .is_some_and(|at| at.elapsed() < TRANSCRIPT_WANTED_FOR)
        })
    }

    #[cfg(test)]
    fn hold_transcript_answers_for_test(&self, hold: bool) {
        if let Ok(mut state) = self.inner.transcript.lock() {
            state.hold_answers = hold;
        }
    }

    /// Replace the E2EE identity/telemetry snapshot sent to current and future
    /// viewers. Identical snapshots are deduplicated before queueing.
    pub fn update_metadata(&self, metadata: LiveShareSessionMetadata) -> Result<(), String> {
        let metadata = metadata_to_wire(metadata);
        metadata
            .validate()
            .map_err(|error| format!("Live Share session metadata is invalid: {error}"))?;
        let mut current = self
            .inner
            .metadata
            .lock()
            .map_err(|_| "sharing metadata state is unavailable".to_owned())?;
        if *current == metadata {
            return Ok(());
        }
        self.inner
            .command
            .try_send(HostCommand::UpdateMetadata(Box::new(metadata.clone())))
            .map_err(|_| "sharing command queue is unavailable".to_owned())?;
        *current = metadata;
        drop(current);
        Ok(())
    }
}

/// Decrypted, non-bearer state used by relayed-session labels and terminal menus.
#[derive(Clone, Debug, PartialEq)]
pub struct JoinShareDisplay {
    pub phase: JoinSharePhase,
    pub attachment: Option<LiveShareAttachmentDisplay>,
    pub last_attachment_error: Option<String>,
    pub file_fetch: Option<LiveShareFileFetchDisplay>,
    pub metadata: LiveShareSessionMetadata,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JoinSharePhase {
    Active,
    Reconnecting { attempt: u32, reason: String },
    Ended(String),
}

struct JoinShareStatus {
    phase: JoinSharePhase,
    attachment: Option<LiveShareAttachmentDisplay>,
    last_attachment_error: Option<String>,
    /// When `attachment` completed or failed; see [`shown_attachment`].
    attachment_settled_at: Option<std::time::Instant>,
    file_fetch: Option<LiveShareFileFetchDisplay>,
    metadata: LiveShareSessionMetadata,
}

impl JoinShareStatus {
    fn display(&self) -> JoinShareDisplay {
        JoinShareDisplay {
            phase: self.phase.clone(),
            attachment: shown_attachment(
                self.attachment.as_ref(),
                self.attachment_settled_at,
                std::time::Instant::now(),
            ),
            last_attachment_error: self.last_attachment_error.clone(),
            file_fetch: self.file_fetch.clone(),
            metadata: self.metadata.clone(),
        }
    }
}

struct JoinShareControllerInner {
    sid: SessionId,
    /// The invite this viewer joined with. "Copy browser link" rebuilds the
    /// browser link from it (ADR-0279).
    invite: Invite,
    command: mpsc::Sender<JoinCommand>,
    transcripts: JoinTranscriptQueue,
    status: Arc<Mutex<JoinShareStatus>>,
    attachment_budget: Arc<Mutex<AttachmentQueueBudget>>,
}

impl Drop for JoinShareControllerInner {
    fn drop(&mut self) {
        let _queued = self.command.try_send(JoinCommand::Disconnect);
    }
}

/// Cloneable UI handle for a terminal relayed from another MuxDock instance.
#[derive(Clone)]
pub struct JoinShareController {
    inner: Arc<JoinShareControllerInner>,
}

impl fmt::Debug for JoinShareController {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JoinShareController")
            .field("status", &"<redacted>")
            .finish()
    }
}

impl JoinShareController {
    /// An active joiner controller with no relay behind it, for tests that
    /// need a session to count as a Live Share relay.
    #[cfg(test)]
    pub(crate) fn detached_for_test() -> Self {
        let (command, _receiver) = mpsc::channel(JOINER_COMMAND_QUEUE_FRAMES);
        Self {
            inner: Arc::new(JoinShareControllerInner {
                sid: SessionId::from_bytes([0; 16]),
                invite: test_relay_invite(),
                command,
                transcripts: JoinTranscriptQueue::new().0,
                status: Arc::new(Mutex::new(JoinShareStatus {
                    phase: JoinSharePhase::Active,
                    attachment: None,
                    last_attachment_error: None,
                    attachment_settled_at: None,
                    file_fetch: None,
                    metadata: LiveShareSessionMetadata::default(),
                })),
                attachment_budget: Arc::new(Mutex::new(AttachmentQueueBudget::default())),
            }),
        }
    }

    #[must_use]
    pub fn session_id(&self) -> SessionId {
        self.inner.sid
    }

    /// The browser link for this session, rebuilt from the invite this viewer
    /// joined with (ADR-0279). A host's revoke stops it admitting new
    /// viewers, and this viewer is not told.
    #[must_use]
    pub fn clipboard_text(&self) -> String {
        clipboard_live_share_text(&self.inner.invite)
    }

    pub fn display(&self) -> JoinShareDisplay {
        self.inner.status.lock().map_or_else(
            |_| JoinShareDisplay {
                phase: JoinSharePhase::Ended("relay state is unavailable".to_owned()),
                attachment: None,
                last_attachment_error: None,
                file_fetch: None,
                metadata: LiveShareSessionMetadata::default(),
            },
            |status| status.display(),
        )
    }

    /// The relay phase alone, without cloning the rest of the display state.
    pub fn phase(&self) -> JoinSharePhase {
        self.inner.status.lock().map_or_else(
            |_| JoinSharePhase::Ended("relay state is unavailable".to_owned()),
            |status| status.phase.clone(),
        )
    }

    /// Stands in for the host's metadata, for tests that need the shared
    /// session's project, label or target kind.
    #[cfg(test)]
    pub(crate) fn set_metadata_for_test(&self, metadata: LiveShareSessionMetadata) {
        if let Ok(mut status) = self.inner.status.lock() {
            status.metadata = metadata;
        }
    }

    /// Ends the relay the way the host or the network would, for tests that
    /// need a viewer whose Live Share is over.
    #[cfg(test)]
    pub(crate) fn set_phase_for_test(&self, phase: JoinSharePhase) {
        if let Ok(mut status) = self.inner.status.lock() {
            status.phase = phase;
        }
    }

    pub fn disconnect(&self) -> Result<(), String> {
        self.inner
            .command
            .try_send(JoinCommand::Disconnect)
            .map_err(|_| "relay command queue is unavailable".to_owned())
    }

    pub fn send_attachments(&self, attachments: Vec<LiveShareAttachment>) -> Result<(), String> {
        if attachments.is_empty() {
            return Ok(());
        }
        if self
            .inner
            .status
            .lock()
            .map_or(true, |status| status.phase != JoinSharePhase::Active)
        {
            return Err("Live Share relay is disconnected".to_owned());
        }
        if attachments.len() > JOINER_ATTACHMENT_BATCH_MAX {
            return Err(format!(
                "at most {JOINER_ATTACHMENT_BATCH_MAX} attachments can be queued at once"
            ));
        }
        let mut total_bytes = 0_usize;
        for attachment in &attachments {
            validate_outbound_attachment(attachment)?;
            total_bytes = total_bytes
                .checked_add(attachment.data.len())
                .ok_or_else(|| "attachment batch is too large".to_owned())?;
        }
        {
            let mut budget = self
                .inner
                .attachment_budget
                .lock()
                .map_err(|_| "attachment queue state is unavailable".to_owned())?;
            let next_bytes = budget
                .bytes
                .checked_add(total_bytes)
                .ok_or_else(|| "attachment queue is full".to_owned())?;
            let next_items = budget
                .items
                .checked_add(attachments.len())
                .ok_or_else(|| "attachment queue is full".to_owned())?;
            if next_bytes > JOINER_ATTACHMENT_QUEUE_MAX_BYTES
                || next_items > JOINER_ATTACHMENT_QUEUE_MAX_ITEMS
                || budget.file_fetch_active
            {
                return Err("wait for the current Live Share file transfer to finish".to_owned());
            }
            budget.bytes = next_bytes;
            budget.items = next_items;
        }
        let queued: Vec<_> = attachments
            .into_iter()
            .map(|attachment| QueuedAttachment {
                _reservation: AttachmentQueueReservation {
                    bytes: attachment.data.len(),
                    budget: Arc::clone(&self.inner.attachment_budget),
                },
                attachment,
            })
            .collect();
        self.inner
            .command
            .try_send(JoinCommand::QueueAttachments(queued))
            .map_err(|_| "attachment queue is unavailable".to_owned())
    }

    /// Ask the host for the shared session's transcript status and, when
    /// `query.max_bytes > 0`, a byte range of it (Session Connect, ADR-0287).
    ///
    /// # Errors
    ///
    /// The relay is not active or cannot take the request.
    pub fn request_transcript(
        &self,
        query: TranscriptQuery,
    ) -> Result<oneshot::Receiver<Result<TranscriptReply, String>>, String> {
        if self
            .inner
            .status
            .lock()
            .map_or(true, |status| status.phase != JoinSharePhase::Active)
        {
            return Err("Live Share relay is disconnected".to_owned());
        }
        if query.max_bytes > LIVE_SHARE_CHUNK_BYTES {
            return Err(format!(
                "a Live Share transcript read is at most {LIVE_SHARE_CHUNK_BYTES} bytes"
            ));
        }
        let request = TranscriptRequestV1 {
            request_id: RequestId::generate()
                .map_err(|_| "could not generate a transcript request ID".to_owned())?,
            binding: query.binding,
            offset: query.offset,
            max_bytes: query.max_bytes,
        };
        request
            .validate()
            .map_err(|error| format!("transcript request is invalid: {error}"))?;
        let reservation = self.inner.transcripts.reserve()?;
        let (completion, receiver) = oneshot::channel();
        self.inner
            .transcripts
            .sender
            .try_send(QueuedTranscriptRequest {
                request,
                completion,
                _reservation: reservation,
            })
            .map_err(|_| "Live Share transcript queue is unavailable".to_owned())?;
        Ok(receiver)
    }

    /// Ask the host to resolve and return one clickable file token. The
    /// returned receiver completes after the downloaded copy has been staged;
    /// opening it remains a UI decision.
    pub fn request_file(
        &self,
        token: Token,
    ) -> Result<oneshot::Receiver<Result<LiveShareFetchedFile, String>>, String> {
        if self
            .inner
            .status
            .lock()
            .map_or(true, |status| status.phase != JoinSharePhase::Active)
        {
            return Err("Live Share relay is disconnected".to_owned());
        }
        if token.kind == TokenKind::WebUrl {
            return Err("web links are opened locally, not fetched from the host".to_owned());
        }
        if token.text.is_empty() || token.text.len() > FILE_FETCH_TEXT_MAX_BYTES {
            return Err("clickable file path is empty or too long".to_owned());
        }
        let reservation = {
            let mut budget = self
                .inner
                .attachment_budget
                .lock()
                .map_err(|_| "file transfer state is unavailable".to_owned())?;
            if budget.items != 0 || budget.file_fetch_active {
                return Err("wait for the current Live Share file transfer to finish".to_owned());
            }
            budget.file_fetch_active = true;
            drop(budget);
            FileFetchQueueReservation {
                budget: Arc::clone(&self.inner.attachment_budget),
            }
        };
        let (completion, receiver) = oneshot::channel();
        self.inner
            .command
            .try_send(JoinCommand::RequestFile(QueuedFileFetch {
                token,
                completion: Some(completion),
                _reservation: reservation,
            }))
            .map_err(|_| "file fetch queue is unavailable".to_owned())?;
        Ok(receiver)
    }
}

/// A completed or failed attachment stays on the pane card and in the tab
/// title this long, then both return to normal (ADR-0259). Before, a failed
/// card stayed until the next upload.
const SETTLED_ATTACHMENT_SHOWN_FOR: Duration = Duration::from_secs(10);

/// What a failed upload says when the host had every byte but the relay gave
/// up waiting for its answer. The host may still file the file and type its
/// path; on 2026-12-01 it did, under a "timed out" card (ADR-0259).
const UNCONFIRMED_ATTACHMENT_MESSAGE: &str =
    "the host received the file but did not confirm in time; it may still be attached";

/// The attachment a pane still shows: a settled one only for
/// [`SETTLED_ATTACHMENT_SHOWN_FOR`] after it settled.
fn shown_attachment(
    attachment: Option<&LiveShareAttachmentDisplay>,
    settled_at: Option<std::time::Instant>,
    now: std::time::Instant,
) -> Option<LiveShareAttachmentDisplay> {
    let expired = settled_at
        .is_some_and(|at| now.saturating_duration_since(at) >= SETTLED_ATTACHMENT_SHOWN_FOR);
    attachment.filter(|_| !expired).cloned()
}

/// The settle time for a newly set attachment display: now for a completed
/// or failed one, otherwise none. A settled card also wakes the UI when it is
/// due to go, since an idle pane may draw nothing else until then.
fn note_attachment_settled(
    attachment: Option<&LiveShareAttachmentDisplay>,
) -> Option<std::time::Instant> {
    let settled = attachment.is_some_and(|attachment| {
        matches!(
            attachment.phase,
            LiveShareAttachmentPhase::Completed | LiveShareAttachmentPhase::Failed(_)
        )
    });
    if !settled {
        return None;
    }
    let _wake = std::thread::Builder::new()
        .name("live-share-card".to_owned())
        .spawn(|| {
            std::thread::sleep(SETTLED_ATTACHMENT_SHOWN_FOR);
            crate::redraw_signal::notify();
        });
    Some(std::time::Instant::now())
}

/// Why a viewer's upload failed, as its card says it.
fn join_attachment_failure_message(reason: AttachmentAbortReason, finish_sent: bool) -> String {
    if reason == AttachmentAbortReason::Timeout && finish_sent {
        UNCONFIRMED_ATTACHMENT_MESSAGE.to_owned()
    } else {
        attachment_abort_message(reason)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveShareAttachmentDisplay {
    pub name: String,
    pub phase: LiveShareAttachmentPhase,
    pub completed_bytes: u64,
    pub total_bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LiveShareAttachmentPhase {
    Queued,
    WaitingForHost,
    Sending,
    Processing,
    Completed,
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveShareFileFetchDisplay {
    pub name: String,
    pub phase: LiveShareFileFetchPhase,
    pub completed_bytes: u64,
    pub total_bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LiveShareFileFetchPhase {
    Requested,
    Preparing,
    WaitingForReceiver,
    Sending,
    Receiving,
    Verifying,
    Completed,
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveShareFetchedFile {
    pub display_name: String,
    pub local_path: PathBuf,
}

#[derive(Clone)]
pub struct LiveShareAttachment {
    pub kind: AttachmentKindV1,
    pub display_name: String,
    pub mime: Option<String>,
    pub data: Vec<u8>,
}

impl fmt::Debug for LiveShareAttachment {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LiveShareAttachment")
            .field("kind", &self.kind)
            .field("display_name", &self.display_name)
            .field("mime", &self.mime)
            .field("data_len", &self.data.len())
            .finish()
    }
}

#[derive(Clone, Debug)]
pub struct HostAttachmentTarget {
    pub dock_target: DockTarget,
    pub local_cwd: PathBuf,
}

/// Session identity and display telemetry relayed to joined Agent Dock cards.
/// Provider configuration, credentials, and provider balance stay local.
#[derive(Clone, Debug, PartialEq)]
pub struct LiveShareSessionMetadata {
    pub project_path: String,
    pub host_label: String,
    pub target_kind: TargetKind,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub git: Option<GitInfo>,
    pub usage: Option<SessionUsage>,
    pub subscription: Option<Box<SubscriptionUsage>>,
}

/// Immutable host identity plus the initial metadata snapshot for one share.
#[derive(Clone, Debug, PartialEq)]
pub struct HostShareSessionInfo {
    pub title: String,
    pub tool: String,
    pub metadata: LiveShareSessionMetadata,
}

impl Default for LiveShareSessionMetadata {
    fn default() -> Self {
        Self {
            project_path: String::new(),
            host_label: "localhost".to_owned(),
            target_kind: TargetKind::Local,
            model: None,
            effort: None,
            git: None,
            usage: None,
            subscription: None,
        }
    }
}

/// Consume the cross-thread dirty bit set by an authenticated metadata update.
/// The app uses this to rebuild joined cards without rebuilding on every PTY
/// output wakeup.
pub fn take_join_metadata_dirty() -> bool {
    JOIN_METADATA_DIRTY.swap(false, Ordering::AcqRel)
}

fn metadata_to_wire(metadata: LiveShareSessionMetadata) -> SessionMetadataV1 {
    SessionMetadataV1 {
        project_path: metadata.project_path,
        host_label: metadata.host_label,
        target_kind: match metadata.target_kind {
            TargetKind::Local => SessionTargetKindV1::Local,
            TargetKind::Ssh => SessionTargetKindV1::Ssh,
            TargetKind::Wsl => SessionTargetKindV1::Wsl,
            TargetKind::Container => SessionTargetKindV1::Container,
        },
        model: metadata.model,
        effort: metadata.effort,
        git: metadata.git.map(|git| SessionGitInfoV1 {
            branch: git.branch,
            dirty: git.dirty,
            changed: git.changed,
            staged: git.staged,
            insertions: git.insertions,
            deletions: git.deletions,
            ahead: git.ahead,
            behind: git.behind,
            worktree: git.worktree.map(|worktree| SessionWorktreeInfoV1 {
                name: worktree.name,
                repo: worktree.repo,
            }),
        }),
        usage: metadata.usage.map(|usage| SessionUsageV1 {
            used_tokens: usage.used_tokens,
            limit_tokens: usage.limit_tokens,
        }),
        subscription: metadata
            .subscription
            .map(|subscription| SessionSubscriptionUsageV1 {
                five_hour_pct: subscription.five_hour_pct,
                week_pct: subscription.week_pct,
                five_hour_resets_at: subscription.five_hour_resets_at,
                week_resets_at: subscription.week_resets_at,
            }),
    }
}

fn metadata_from_wire(metadata: SessionMetadataV1) -> LiveShareSessionMetadata {
    LiveShareSessionMetadata {
        project_path: metadata.project_path,
        host_label: metadata.host_label,
        target_kind: match metadata.target_kind {
            SessionTargetKindV1::Local => TargetKind::Local,
            SessionTargetKindV1::Ssh => TargetKind::Ssh,
            SessionTargetKindV1::Wsl => TargetKind::Wsl,
            SessionTargetKindV1::Container => TargetKind::Container,
        },
        model: metadata.model,
        effort: metadata.effort,
        git: metadata.git.map(|git| GitInfo {
            branch: git.branch,
            dirty: git.dirty,
            changed: git.changed,
            staged: git.staged,
            insertions: git.insertions,
            deletions: git.deletions,
            ahead: git.ahead,
            behind: git.behind,
            worktree: git.worktree.map(|worktree| WorktreeInfo {
                name: worktree.name,
                repo: worktree.repo,
            }),
        }),
        usage: metadata.usage.map(|usage| SessionUsage {
            used_tokens: usage.used_tokens,
            limit_tokens: usage.limit_tokens,
        }),
        subscription: metadata.subscription.map(|subscription| {
            Box::new(SubscriptionUsage {
                five_hour_pct: subscription.five_hour_pct,
                week_pct: subscription.week_pct,
                five_hour_resets_at: subscription.five_hour_resets_at,
                week_resets_at: subscription.week_resets_at,
            })
        }),
    }
}

pub fn prepare_attachments(items: Vec<IngestItem>) -> Result<Vec<LiveShareAttachment>, String> {
    if items.len() > JOINER_ATTACHMENT_BATCH_MAX {
        return Err(format!(
            "at most {JOINER_ATTACHMENT_BATCH_MAX} attachments can be queued at once"
        ));
    }
    let mut remaining_bytes = JOINER_ATTACHMENT_QUEUE_MAX_BYTES;
    items
        .into_iter()
        .map(|item| {
            let attachment = match item {
                IngestItem::Path(path) => prepare_path_attachment(&path, remaining_bytes)?,
                IngestItem::Bytes {
                    data,
                    suggested_name,
                } => {
                    validate_attachment_preparation_size(data.len(), remaining_bytes)?;
                    LiveShareAttachment {
                        kind: AttachmentKindV1::Image,
                        display_name: sanitize_attachment_name(&suggested_name),
                        mime: Some("image/png".to_owned()),
                        data,
                    }
                }
            };
            remaining_bytes -= attachment.data.len();
            Ok(attachment)
        })
        .collect()
}

fn prepare_path_attachment(
    path: &Path,
    remaining_bytes: usize,
) -> Result<LiveShareAttachment, String> {
    let metadata =
        fs::metadata(path).map_err(|error| format!("read {}: {error}", path.display()))?;
    if !metadata.is_file() {
        return Err(format!("{} is not a regular file", path.display()));
    }
    let declared_size =
        usize::try_from(metadata.len()).map_err(|_| format!("{} is too large", path.display()))?;
    validate_attachment_preparation_size(declared_size, remaining_bytes)
        .map_err(|error| format!("{}: {error}", path.display()))?;
    // Bound the read too: a file may grow after its metadata was inspected.
    let file = fs::File::open(path).map_err(|error| format!("read {}: {error}", path.display()))?;
    let mut data = Vec::with_capacity(declared_size.saturating_add(1));
    file.take(metadata.len().saturating_add(1))
        .read_to_end(&mut data)
        .map_err(|error| format!("read {}: {error}", path.display()))?;
    if data.len() != declared_size {
        return Err(format!(
            "{} changed while it was being read",
            path.display()
        ));
    }
    let display_name = path.file_name().map_or_else(
        || "attachment".to_owned(),
        |name| name.to_string_lossy().into_owned(),
    );
    Ok(LiveShareAttachment {
        kind: AttachmentKindV1::File,
        display_name: sanitize_attachment_name(&display_name),
        mime: None,
        data,
    })
}

fn validate_attachment_preparation_size(size: usize, remaining_bytes: usize) -> Result<(), String> {
    validate_attachment_size(size)?;
    if size > remaining_bytes {
        return Err(format!(
            "attachment batch exceeds the {} MiB queue limit",
            JOINER_ATTACHMENT_QUEUE_MAX_BYTES / (1024 * 1024)
        ));
    }
    Ok(())
}

fn validate_attachment_size(size: usize) -> Result<(), String> {
    let size = u64::try_from(size).map_err(|_| "attachment is too large".to_owned())?;
    if size > ATTACHMENT_MAX_BYTES {
        return Err(format!(
            "attachment exceeds the {} MiB limit",
            ATTACHMENT_MAX_BYTES / (1024 * 1024)
        ));
    }
    Ok(())
}

fn validate_outbound_attachment(attachment: &LiveShareAttachment) -> Result<(), String> {
    validate_attachment_size(attachment.data.len())?;
    if attachment.display_name.is_empty()
        || attachment.display_name.len() > ATTACHMENT_NAME_MAX_BYTES
    {
        return Err("attachment name is invalid".to_owned());
    }
    if attachment
        .mime
        .as_deref()
        .is_some_and(|mime| mime.is_empty() || mime.len() > 127)
    {
        return Err("attachment MIME type is invalid".to_owned());
    }
    Ok(())
}

fn sanitize_attachment_name(name: &str) -> String {
    let basename = name
        .rsplit(['/', '\\'])
        .find(|part| !part.is_empty())
        .unwrap_or("attachment");
    let mut sanitized: String = basename
        .chars()
        .map(|ch| {
            if ch.is_control() || matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
            {
                '_'
            } else {
                ch
            }
        })
        .collect();
    let trimmed = sanitized.trim().trim_end_matches(['.', ' ']);
    if trimmed.len() != sanitized.len() {
        sanitized = String::from(trimmed);
    }
    if sanitized.is_empty() || sanitized == "." || sanitized == ".." {
        sanitized.clear();
        sanitized.push_str("attachment");
    }
    let stem = sanitized
        .split_once('.')
        .map_or(sanitized.as_str(), |(stem, _)| stem);
    let reserved = [
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
        "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];
    if reserved
        .iter()
        .any(|candidate| stem.eq_ignore_ascii_case(candidate))
    {
        sanitized.insert(0, '_');
    }
    truncate_utf8(sanitized, ATTACHMENT_NAME_MAX_BYTES)
}

fn truncate_utf8(mut value: String, max_bytes: usize) -> String {
    if value.len() <= max_bytes {
        return value;
    }
    let mut end = max_bytes;
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    value.truncate(end);
    value
}

fn stage_live_share_file(
    sid: SessionId,
    transfer_id: TransferId,
    display_name: &str,
    bytes: &[u8],
) -> Result<LiveShareFetchedFile, String> {
    let data_root =
        muxdock_platform::data_dir().unwrap_or_else(|| std::env::temp_dir().join("muxdock"));
    stage_live_share_file_at(&data_root, sid, transfer_id, display_name, bytes)
}

fn stage_live_share_file_at(
    data_root: &Path,
    sid: SessionId,
    transfer_id: TransferId,
    display_name: &str,
    bytes: &[u8],
) -> Result<LiveShareFetchedFile, String> {
    validate_attachment_size(bytes.len())?;
    let display_name = sanitize_attachment_name(display_name);
    if !muxdock_core::pathopen::is_recognized_safe(&display_name) {
        return Err("downloaded file type is not safe to open".to_owned());
    }
    let session_dir = data_root.join("live-share-open").join(sid.to_base64url());
    fs::create_dir_all(&session_dir).map_err(|error| {
        format!(
            "create Live Share download directory {}: {error}",
            session_dir.display()
        )
    })?;
    let transfer_dir = session_dir.join(transfer_id.to_base64url());
    fs::create_dir(&transfer_dir).map_err(|error| {
        format!(
            "create Live Share transfer directory {}: {error}",
            transfer_dir.display()
        )
    })?;
    let part_path = transfer_dir.join(".download.part");
    let local_path = transfer_dir.join(&display_name);
    let result = (|| {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&part_path)
            .map_err(|error| format!("create {}: {error}", part_path.display()))?;
        file.write_all(bytes)
            .map_err(|error| format!("write {}: {error}", part_path.display()))?;
        file.flush()
            .map_err(|error| format!("flush {}: {error}", part_path.display()))?;
        drop(file);
        fs::rename(&part_path, &local_path).map_err(|error| {
            format!(
                "finish Live Share download {}: {error}",
                local_path.display()
            )
        })?;
        Ok(LiveShareFetchedFile {
            display_name,
            local_path: local_path.clone(),
        })
    })();
    if result.is_err() {
        let _removed = fs::remove_file(&part_path);
        let _removed = fs::remove_file(&local_path);
        let _removed = fs::remove_dir(&transfer_dir);
    }
    result
}

pub fn cleanup_staged_file(path: &Path) {
    let _removed = fs::remove_file(path);
    if let Some(parent) = path.parent() {
        let _removed = fs::remove_dir(parent);
    }
}

struct AttachmentQueueReservation {
    bytes: usize,
    budget: Arc<Mutex<AttachmentQueueBudget>>,
}

#[derive(Default)]
struct AttachmentQueueBudget {
    bytes: usize,
    items: usize,
    file_fetch_active: bool,
}

impl Drop for AttachmentQueueReservation {
    fn drop(&mut self) {
        if let Ok(mut budget) = self.budget.lock() {
            budget.bytes = budget.bytes.saturating_sub(self.bytes);
            budget.items = budget.items.saturating_sub(1);
        }
    }
}

struct QueuedAttachment {
    attachment: LiveShareAttachment,
    _reservation: AttachmentQueueReservation,
}

struct FileFetchQueueReservation {
    budget: Arc<Mutex<AttachmentQueueBudget>>,
}

impl Drop for FileFetchQueueReservation {
    fn drop(&mut self) {
        if let Ok(mut budget) = self.budget.lock() {
            budget.file_fetch_active = false;
        }
    }
}

struct QueuedFileFetch {
    token: Token,
    completion: Option<oneshot::Sender<Result<LiveShareFetchedFile, String>>>,
    _reservation: FileFetchQueueReservation,
}

/// A viewer's Session Connect transcript requests on their way to the relay
/// loop (ADR-0287). They have a queue of their own so that a burst of them
/// never fills the small command queue that carries `Disconnect`.
struct JoinTranscriptQueue {
    sender: mpsc::Sender<QueuedTranscriptRequest>,
    /// Requests queued or awaiting the host's answer.
    outstanding: Arc<AtomicUsize>,
}

impl JoinTranscriptQueue {
    fn new() -> (Self, mpsc::Receiver<QueuedTranscriptRequest>) {
        let (sender, receiver) = mpsc::channel(JOINER_TRANSCRIPT_MAX_OUTSTANDING);
        (
            Self {
                sender,
                outstanding: Arc::new(AtomicUsize::new(0)),
            },
            receiver,
        )
    }

    fn reserve(&self) -> Result<TranscriptRequestReservation, String> {
        let previous = self.outstanding.fetch_add(1, Ordering::SeqCst);
        // Released on drop, also when refused here.
        let reservation = TranscriptRequestReservation {
            outstanding: Arc::clone(&self.outstanding),
        };
        if previous >= JOINER_TRANSCRIPT_MAX_OUTSTANDING {
            return Err("Live Share is busy with other transcript requests".to_owned());
        }
        Ok(reservation)
    }
}

struct TranscriptRequestReservation {
    outstanding: Arc<AtomicUsize>,
}

impl Drop for TranscriptRequestReservation {
    fn drop(&mut self) {
        self.outstanding.fetch_sub(1, Ordering::SeqCst);
    }
}

struct QueuedTranscriptRequest {
    request: TranscriptRequestV1,
    completion: oneshot::Sender<Result<TranscriptReply, String>>,
    _reservation: TranscriptRequestReservation,
}

impl QueuedTranscriptRequest {
    fn complete(self, result: Result<TranscriptReply, String>) {
        let _receiver_gone = self.completion.send(result);
    }
}

impl QueuedFileFetch {
    fn complete(mut self, result: Result<LiveShareFetchedFile, String>) {
        if let Some(completion) = self.completion.take()
            && let Err(Ok(fetched)) = completion.send(result)
        {
            cleanup_staged_file(&fetched.local_path);
        }
    }
}

/// Fully bootstrapped relayed terminal ready to install in the session arena.
#[derive(Clone)]
pub struct JoinedLiveShare {
    pub title: String,
    pub tool: String,
    pub metadata: LiveShareSessionMetadata,
    pub terminal: Arc<TerminalRuntime>,
    pub writer: Arc<Mutex<Box<dyn Write + Send>>>,
    pub controller: JoinShareController,
}

impl fmt::Debug for JoinedLiveShare {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JoinedLiveShare")
            .field("title", &self.title)
            .field("tool", &self.tool)
            .field("metadata", &self.metadata)
            .field("terminal", &"<shared terminal>")
            .field("writer", &"<encrypted relay>")
            .field("controller", &self.controller)
            .finish()
    }
}

struct JoinInputWriter {
    sender: mpsc::Sender<Vec<u8>>,
    command: mpsc::Sender<JoinCommand>,
    status: Arc<Mutex<JoinShareStatus>>,
}

impl Write for JoinInputWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if bytes.is_empty() {
            return Ok(0);
        }
        if self
            .status
            .lock()
            .map_or(true, |status| status.phase != JoinSharePhase::Active)
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "Live Share relay is disconnected",
            ));
        }
        let accepted = bytes.len().min(VIEWER_INPUT_MAX_BYTES);
        if let Err(error) = self.sender.try_send(bytes[..accepted].to_vec()) {
            return Err(match error {
                mpsc::error::TrySendError::Full(_) => {
                    set_join_ended(
                        &self.status,
                        "relay input queue is full; disconnected".to_owned(),
                    );
                    let _queued = self.command.try_send(JoinCommand::Disconnect);
                    std::io::Error::new(
                        std::io::ErrorKind::WouldBlock,
                        "Live Share input queue is full",
                    )
                }
                mpsc::error::TrySendError::Closed(_) => std::io::Error::new(
                    std::io::ErrorKind::BrokenPipe,
                    "Live Share relay is disconnected",
                ),
            });
        }
        Ok(accepted)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

enum JoinCommand {
    QueueAttachments(Vec<QueuedAttachment>),
    RequestFile(QueuedFileFetch),
    Disconnect,
}

struct OutgoingAttachment {
    queued: QueuedAttachment,
    transfer_id: TransferId,
    sha256: [u8; 32],
    total_chunks: u32,
    sent_chunks: u32,
    acknowledged_chunks: u32,
    finish_sent: bool,
}

impl OutgoingAttachment {
    fn new(queued: QueuedAttachment) -> Result<Self, String> {
        let transfer_id = TransferId::generate()
            .map_err(|_| "could not generate an attachment transfer ID".to_owned())?;
        let sha256 = Sha256::digest(&queued.attachment.data).into();
        let total_chunks = attachment_total_chunks(queued.attachment.data.len())?;
        Ok(Self {
            queued,
            transfer_id,
            sha256,
            total_chunks,
            sent_chunks: 0,
            acknowledged_chunks: 0,
            finish_sent: false,
        })
    }

    fn total_size(&self) -> u64 {
        u64::try_from(self.queued.attachment.data.len()).unwrap_or(u64::MAX)
    }
}

#[derive(Default)]
struct JoinAttachmentRuntime {
    pending: VecDeque<QueuedAttachment>,
    current: Option<OutgoingAttachment>,
}

impl JoinAttachmentRuntime {
    /// Preserve only work that has not been offered on the wire. The current
    /// transfer is deliberately dropped because its Host result may have been
    /// lost after staging; replaying it could inject a duplicate reference.
    fn into_reconnect_pending(self) -> VecDeque<QueuedAttachment> {
        let mut pending = VecDeque::new();
        pending.extend(self.pending);
        pending
    }
}

struct JoinLoopState {
    route_sequences: RouteSequences,
    inbound_sequences: SequenceTracker,
    terminal_stream: ActiveTerminalStream,
    /// Starts awaiting a reset frame after every snapshot (ADR-0257).
    output_decoder: OutputDecoderV1,
    attachments: JoinAttachmentRuntime,
    file_fetch: Option<IncomingFileFetch>,
    /// Transcript requests sent on this connection, awaiting the host.
    transcripts: HashMap<RequestId, QueuedTranscriptRequest>,
}

/// What the relay loop receives from the app, kept across reconnects.
struct JoinReceivers {
    input: mpsc::Receiver<Vec<u8>>,
    command: mpsc::Receiver<JoinCommand>,
    transcript: mpsc::Receiver<QueuedTranscriptRequest>,
}

const JOIN_RECONNECTING: &str = "Live Share host is reconnecting";

struct IncomingFileFetch {
    transfer_id: TransferId,
    queued: QueuedFileFetch,
    state: IncomingFileFetchState,
}

enum IncomingFileFetchState {
    WaitingForHost,
    Receiving {
        display_name: String,
        declared_size: u64,
        total_chunks: u32,
        next_chunk_index: u32,
        bytes: Vec<u8>,
        invalid_reason: Option<AttachmentAbortReason>,
    },
    Staging {
        display_name: String,
        declared_size: u64,
    },
}

#[derive(Debug)]
enum JoinerBinaryAction {
    None,
    AttachmentAck {
        transfer_id: TransferId,
        next_chunk_index: u32,
        credit_chunks: u32,
    },
    AttachmentResult {
        transfer_id: TransferId,
        result: AttachmentResultV1,
    },
    FileFetchResponse {
        transfer_id: TransferId,
        response: FileFetchResponseV1,
    },
    FileFetchChunk {
        transfer_id: TransferId,
        chunk_index: u32,
        bytes: Vec<u8>,
    },
    FileFetchFinish {
        transfer_id: TransferId,
        total_size: u64,
        total_chunks: u32,
        sha256: [u8; 32],
    },
    TranscriptResponse(TranscriptResponseV1),
}

fn attachment_total_chunks(size: usize) -> Result<u32, String> {
    let chunks = size.div_ceil(BULK_CHUNK_MAX_BYTES);
    u32::try_from(chunks).map_err(|_| "attachment has too many chunks".to_owned())
}

fn attachment_bytes_through(chunk_count: u32, total_size: u64) -> u64 {
    u64::from(chunk_count)
        .saturating_mul(u64::try_from(BULK_CHUNK_MAX_BYTES).unwrap_or(u64::MAX))
        .min(total_size)
}

struct JoinRunContext {
    /// Explicit per-join staging scope for isolated callers. None preserves the
    /// production data directory lookup at the moment the file is staged.
    file_staging_root: Option<PathBuf>,
    sid: SessionId,
    client_id: ClientId,
    attachment_credit_chunks: u32,
    broker: Url,
    token: JoinToken,
    room_key: RoomKey,
    terminal: Arc<TerminalRuntime>,
    status: Arc<Mutex<JoinShareStatus>>,
}

struct JoinFileStageCompletion {
    transfer_id: TransferId,
    result: Result<LiveShareFetchedFile, String>,
}

struct JoinBootstrap {
    title: String,
    tool: String,
    metadata: LiveShareSessionMetadata,
    snapshot_id: SnapshotId,
    base_terminal_seq: TerminalSeq,
    terminal: Arc<TerminalRuntime>,
    inbound_sequences: SequenceTracker,
}

struct PendingSnapshot {
    snapshot_id: SnapshotId,
    base_terminal_seq: TerminalSeq,
    descriptor: SnapshotDescriptorV1,
    total_chunks: u32,
    reassembler: SnapshotReassemblerV1,
}

/// Join an existing Live Share room and return only after its semantic terminal
/// snapshot has been authenticated and restored.
pub async fn join_live_share(
    policy: BrokerUrlPolicy,
    invite_text: String,
) -> Result<JoinedLiveShare, String> {
    join_live_share_with_staging_root(policy, invite_text, None).await
}

/// Open a broker WebSocket with Nagle's algorithm disabled.
///
/// Terminal input and output travel as small interactive frames. With Nagle
/// on, a frame waits while an earlier one is still unacknowledged, which adds
/// up to a network round trip per hop to typed input and its echo.
async fn connect_broker(
    url: &str,
) -> Result<
    (
        WebSocketStream<MaybeTlsStream<TcpStream>>,
        tungstenite::handshake::client::Response,
    ),
    tungstenite::Error,
> {
    connect_async_with_config(url, None, true).await
}

async fn join_live_share_with_staging_root(
    policy: BrokerUrlPolicy,
    invite_text: String,
    file_staging_root: Option<PathBuf>,
) -> Result<JoinedLiveShare, String> {
    let encoded = Zeroizing::new(invite_text);
    let invite = Invite::parse_with_policy(encoded.trim(), policy)
        .map_err(|error| format!("Live Share invite is invalid: {error}"))?;
    let sid = invite.session_id();
    let token = invite.join_token().clone();
    let room_key = invite.room_key().clone();
    let broker = invite.broker_request_url().clone();

    let mut socket = time::timeout(CONNECT_TIMEOUT, connect_broker(broker.as_str()))
        .await
        .map_err(|_| "Live Share broker connection timed out".to_owned())?
        .map_err(|error| format!("Live Share broker is unreachable: {error}"))?
        .0;
    send_control(
        &mut socket,
        &ControlFrameV1::Join {
            protocol_version: SHARE_PROTOCOL_VERSION,
            sid,
            token,
        },
    )
    .await?;
    let (client_id, attachment_credit_chunks) = receive_join_ok(&mut socket, sid).await?;
    let bootstrap = receive_join_bootstrap(&mut socket, sid, &room_key, client_id, None).await?;

    let mut route_sequences = RouteSequences::new();
    send_joiner_sealed(
        &mut socket,
        &mut route_sequences,
        &room_key,
        sid,
        client_id,
        RouteMetadataV1::TerminalSnapshotAck {
            snapshot_id: bootstrap.snapshot_id,
            base_terminal_seq: bootstrap.base_terminal_seq,
        },
        SealedPayloadV1::TerminalSnapshotAck {
            snapshot_id: bootstrap.snapshot_id,
            base_terminal_seq: bootstrap.base_terminal_seq,
        },
    )
    .await?;

    let (input_sender, input_receiver) = mpsc::channel(JOINER_INPUT_QUEUE_FRAMES);
    let (command_sender, command_receiver) = mpsc::channel(JOINER_COMMAND_QUEUE_FRAMES);
    let (transcripts, transcript_receiver) = JoinTranscriptQueue::new();
    let status = Arc::new(Mutex::new(JoinShareStatus {
        phase: JoinSharePhase::Active,
        attachment: None,
        last_attachment_error: None,
        attachment_settled_at: None,
        file_fetch: None,
        metadata: bootstrap.metadata.clone(),
    }));
    let attachment_budget = Arc::new(Mutex::new(AttachmentQueueBudget::default()));
    let relay_token = invite.join_token().clone();
    let controller = JoinShareController {
        inner: Arc::new(JoinShareControllerInner {
            sid,
            invite,
            command: command_sender.clone(),
            transcripts,
            status: Arc::clone(&status),
            attachment_budget,
        }),
    };
    let terminal = bootstrap.terminal;
    let context = JoinRunContext {
        file_staging_root,
        sid,
        client_id,
        attachment_credit_chunks,
        broker,
        token: relay_token,
        room_key,
        terminal: Arc::clone(&terminal),
        status,
    };
    let active_stream = ActiveTerminalStream::from_snapshot_boundary(SnapshotBoundary::new(
        bootstrap.base_terminal_seq,
    ));
    tokio::spawn(run_joiner_socket(
        socket,
        JoinReceivers {
            input: input_receiver,
            command: command_receiver,
            transcript: transcript_receiver,
        },
        route_sequences,
        bootstrap.inbound_sequences,
        active_stream,
        context,
    ));

    Ok(JoinedLiveShare {
        title: bootstrap.title,
        tool: bootstrap.tool,
        metadata: bootstrap.metadata,
        terminal,
        writer: Arc::new(Mutex::new(Box::new(JoinInputWriter {
            sender: input_sender,
            command: command_sender,
            status: Arc::clone(&controller.inner.status),
        }))),
        controller,
    })
}

/// Check whether a complete invite can currently join, without creating a
/// viewer or asking the host to bootstrap terminal state.
pub async fn probe_live_share(
    policy: BrokerUrlPolicy,
    invite_text: String,
) -> LiveShareProbeResult {
    let encoded = Zeroizing::new(invite_text);
    let Ok(invite) = Invite::parse_with_policy(encoded.trim(), policy) else {
        return LiveShareProbeResult::Unavailable("Saved invite is invalid".to_owned());
    };
    let sid = invite.session_id();
    let token = invite.join_token().clone();
    let broker = invite.broker_request_url().clone();

    let connected = time::timeout(CONNECT_TIMEOUT, connect_broker(broker.as_str())).await;
    let Ok(connected) = connected else {
        return LiveShareProbeResult::Unknown("Status check timed out".to_owned());
    };
    let Ok((mut socket, _response)) = connected else {
        return LiveShareProbeResult::Unknown("Server could not be reached".to_owned());
    };
    if send_control(
        &mut socket,
        &ControlFrameV1::Probe {
            protocol_version: SHARE_PROTOCOL_VERSION,
            sid,
            token,
        },
    )
    .await
    .is_err()
    {
        return LiveShareProbeResult::Unknown("Could not verify availability".to_owned());
    }

    time::timeout(CONNECT_TIMEOUT, async {
        loop {
            let Some(message) = socket.next().await else {
                return LiveShareProbeResult::Unknown(
                    "Server does not support status checks".to_owned(),
                );
            };
            let Ok(message) = message else {
                return LiveShareProbeResult::Unknown("Could not verify availability".to_owned());
            };
            match message {
                Message::Text(text) => {
                    let Ok(frame) = muxdock_share_proto::control::decode(text.as_bytes()) else {
                        return LiveShareProbeResult::Unknown(
                            "Server does not support status checks".to_owned(),
                        );
                    };
                    return match frame {
                        ControlFrameV1::ProbeOk {
                            sid: response_sid,
                            can_join: true,
                        } if response_sid == sid => LiveShareProbeResult::Available,
                        ControlFrameV1::ProbeOk {
                            sid: response_sid,
                            can_join: false,
                        } if response_sid == sid => {
                            LiveShareProbeResult::Unavailable("Room is currently full".to_owned())
                        }
                        ControlFrameV1::Error { code } => probe_error_result(code),
                        _ => LiveShareProbeResult::Unknown(
                            "Server does not support status checks".to_owned(),
                        ),
                    };
                }
                Message::Ping(payload) => {
                    if send_ws(&mut socket, Message::Pong(payload)).await.is_err() {
                        return LiveShareProbeResult::Unknown(
                            "Could not verify availability".to_owned(),
                        );
                    }
                }
                Message::Close(_) => {
                    return LiveShareProbeResult::Unknown(
                        "Server does not support status checks".to_owned(),
                    );
                }
                Message::Binary(_) | Message::Pong(_) | Message::Frame(_) => {}
            }
        }
    })
    .await
    .unwrap_or_else(|_| LiveShareProbeResult::Unknown("Status check timed out".to_owned()))
}

fn probe_error_result(code: ProtocolErrorCode) -> LiveShareProbeResult {
    match code {
        ProtocolErrorCode::UnknownRoom | ProtocolErrorCode::RoomClosed => {
            LiveShareProbeResult::Unavailable("Room is no longer active".to_owned())
        }
        ProtocolErrorCode::TokenRevoked | ProtocolErrorCode::InviteInvalid => {
            LiveShareProbeResult::Unavailable("Invite was revoked or replaced".to_owned())
        }
        ProtocolErrorCode::ProtocolMismatch => {
            LiveShareProbeResult::Unavailable("Live Share version is incompatible".to_owned())
        }
        ProtocolErrorCode::InvalidMessage => {
            LiveShareProbeResult::Unknown("Server does not support status checks".to_owned())
        }
        ProtocolErrorCode::RateLimited => {
            LiveShareProbeResult::Unknown("Status check was rate limited".to_owned())
        }
        ProtocolErrorCode::HostUnavailable => {
            LiveShareProbeResult::Unknown("Host is reconnecting".to_owned())
        }
        _ => LiveShareProbeResult::Unknown("Could not verify availability".to_owned()),
    }
}

async fn receive_join_ok(
    socket: &mut HostSocket,
    expected_sid: SessionId,
) -> Result<(ClientId, u32), String> {
    time::timeout(CONNECT_TIMEOUT, async {
        loop {
            let message = socket
                .next()
                .await
                .ok_or_else(|| "Live Share broker closed during join".to_owned())?
                .map_err(|error| format!("Live Share broker read failed: {error}"))?;
            match message {
                Message::Text(text) => {
                    let frame = muxdock_share_proto::control::decode(text.as_bytes())
                        .map_err(|_| "Live Share broker sent invalid control data".to_owned())?;
                    return match frame {
                        ControlFrameV1::JoinOk {
                            sid,
                            client_id,
                            attachment_credit_chunks,
                        } if sid == expected_sid
                            && (1..=ATTACHMENT_CREDIT_MAX_CHUNKS)
                                .contains(&attachment_credit_chunks) =>
                        {
                            Ok((client_id, attachment_credit_chunks))
                        }
                        ControlFrameV1::Error { code } => Err(protocol_error_message(code)),
                        _ => Err("Live Share broker sent an unexpected join response".to_owned()),
                    };
                }
                Message::Ping(payload) => send_ws(socket, Message::Pong(payload)).await?,
                Message::Close(_) => {
                    return Err("Live Share broker closed during join".to_owned());
                }
                Message::Binary(_) | Message::Pong(_) | Message::Frame(_) => {}
            }
        }
    })
    .await
    .map_err(|_| "Live Share join timed out".to_owned())?
}

async fn receive_join_bootstrap(
    socket: &mut HostSocket,
    sid: SessionId,
    room_key: &RoomKey,
    client_id: ClientId,
    existing_terminal: Option<Arc<TerminalRuntime>>,
) -> Result<JoinBootstrap, String> {
    time::timeout(BOOTSTRAP_TIMEOUT, async {
        let mut session_info: Option<(String, String, SessionMetadataV1)> = None;
        let mut pending_snapshot: Option<PendingSnapshot> = None;
        let mut inbound_sequences = SequenceTracker::default();
        loop {
            let message = socket
                .next()
                .await
                .ok_or_else(|| "Live Share broker closed during terminal bootstrap".to_owned())?
                .map_err(|error| format!("Live Share broker read failed: {error}"))?;
            match message {
                Message::Text(text) => {
                    let frame = muxdock_share_proto::control::decode(text.as_bytes())
                        .map_err(|_| "Live Share broker sent invalid control data".to_owned())?;
                    match frame {
                        ControlFrameV1::Closed {
                            sid: closed_sid,
                            reason,
                        } if closed_sid == sid => return Err(room_closed_message(reason)),
                        ControlFrameV1::Error { code } => {
                            return Err(protocol_error_message(code));
                        }
                        ControlFrameV1::Ping => {
                            send_control(socket, &ControlFrameV1::Pong).await?;
                        }
                        ControlFrameV1::Pong
                        | ControlFrameV1::PresenceChanged { sid: _, clients: _ } => {}
                        _ => {
                            return Err(
                                "Live Share broker sent unexpected bootstrap control data"
                                    .to_owned(),
                            );
                        }
                    }
                }
                Message::Binary(frame) => {
                    let envelope = sealed::decode(&frame).map_err(|_| {
                        "Live Share broker sent an invalid encrypted frame".to_owned()
                    })?;
                    let payload = sealed::open(
                        room_key,
                        sid,
                        Recipient::Joiner(client_id),
                        &mut inbound_sequences,
                        &envelope,
                    )
                    .map_err(|_| {
                        "Live Share encrypted frame authentication failed".to_owned()
                    })?;
                    match payload {
                        SealedPayloadV1::SessionInfo {
                            title,
                            tool,
                            metadata,
                        } => {
                            // A host collector may resolve model/git while the
                            // semantic snapshot is still being encoded. Keep the
                            // newest authenticated metadata rather than treating
                            // that legitimate in-bootstrap update as a duplicate.
                            session_info = Some((title, tool, *metadata));
                        }
                        SealedPayloadV1::TerminalSnapshotBegin {
                            snapshot_id,
                            base_terminal_seq,
                            format_version,
                            compressed_size,
                            decoded_size,
                            sha256,
                        } => {
                            if pending_snapshot.is_some() {
                                return Err(
                                    "Live Share host sent overlapping terminal snapshots"
                                        .to_owned(),
                                );
                            }
                            let descriptor = SnapshotDescriptorV1 {
                                format_version,
                                compressed_size,
                                decoded_size,
                                sha256,
                            };
                            let total_chunks = descriptor.total_chunks().map_err(|error| {
                                format!("Live Share terminal snapshot is invalid: {error}")
                            })?;
                            let reassembler =
                                SnapshotReassemblerV1::new(descriptor, total_chunks).map_err(
                                    |error| {
                                        format!(
                                            "Live Share terminal snapshot is invalid: {error}"
                                        )
                                    },
                                )?;
                            pending_snapshot = Some(PendingSnapshot {
                                snapshot_id,
                                base_terminal_seq,
                                descriptor,
                                total_chunks,
                                reassembler,
                            });
                        }
                        SealedPayloadV1::TerminalSnapshotChunk {
                            snapshot_id,
                            chunk_index,
                            bytes,
                        } => {
                            let pending = pending_snapshot.as_mut().ok_or_else(|| {
                                "Live Share snapshot chunk arrived before its header".to_owned()
                            })?;
                            if pending.snapshot_id != snapshot_id {
                                return Err(
                                    "Live Share snapshot chunk belongs to another snapshot"
                                        .to_owned(),
                                );
                            }
                            pending
                                .reassembler
                                .push(chunk_index, &bytes)
                                .map_err(|error| {
                                    format!(
                                        "Live Share terminal snapshot chunk is invalid: {error}"
                                    )
                                })?;
                        }
                        SealedPayloadV1::TerminalSnapshotFinish {
                            snapshot_id,
                            total_chunks,
                        } => {
                            let pending = pending_snapshot.take().ok_or_else(|| {
                                "Live Share snapshot finished before it began".to_owned()
                            })?;
                            if pending.snapshot_id != snapshot_id
                                || pending.total_chunks != total_chunks
                            {
                                return Err(
                                    "Live Share terminal snapshot boundary is invalid".to_owned()
                                );
                            }
                            let compressed =
                                pending.reassembler.finish().map_err(|error| {
                                    format!(
                                        "Live Share terminal snapshot is incomplete: {error}"
                                    )
                                })?;
                            let descriptor = pending.descriptor;
                            let expected_base_terminal_seq = pending.base_terminal_seq;
                            let existing_terminal = existing_terminal.clone();
                            let (base_terminal_seq, terminal) =
                                tokio::task::spawn_blocking(move || {
                                    let snapshot = decode_snapshot(&compressed, descriptor)
                                        .map_err(|error| {
                                            format!(
                                                "Live Share terminal snapshot verification failed: {error}"
                                            )
                                        })?;
                                    if snapshot.base_terminal_seq != expected_base_terminal_seq {
                                        return Err(
                                            "Live Share terminal snapshot sequence does not match"
                                                .to_owned(),
                                        );
                                    }
                                    if let Some(terminal) = existing_terminal {
                                        terminal
                                            .restore_bootstrap(snapshot)
                                            .map(|base_terminal_seq| {
                                                (base_terminal_seq, terminal)
                                            })
                                            .map_err(|error| {
                                                format!(
                                                    "Live Share terminal snapshot import failed: {error}"
                                                )
                                            })
                                    } else {
                                        TerminalRuntime::from_bootstrap(snapshot).map_err(
                                            |error| {
                                                format!(
                                                    "Live Share terminal snapshot import failed: {error}"
                                                )
                                            },
                                        )
                                    }
                                })
                                .await
                                .map_err(|_| {
                                    "Live Share terminal snapshot worker failed".to_owned()
                                })??;
                            if base_terminal_seq != pending.base_terminal_seq {
                                return Err(
                                    "Live Share terminal snapshot sequence does not match"
                                        .to_owned(),
                                );
                            }
                            let (title, tool, metadata) = session_info.take().ok_or_else(|| {
                                "Live Share session metadata was not received".to_owned()
                            })?;
                            return Ok(JoinBootstrap {
                                title,
                                tool,
                                metadata: metadata_from_wire(metadata),
                                snapshot_id,
                                base_terminal_seq,
                                terminal,
                                inbound_sequences,
                            });
                        }
                        SealedPayloadV1::HostOutput { .. }
                        | SealedPayloadV1::TerminalResize { .. } => {
                            return Err(
                                "Live Share terminal data arrived before snapshot acknowledgement"
                                    .to_owned(),
                            );
                        }
                        SealedPayloadV1::AttachmentAck { .. }
                        | SealedPayloadV1::AttachmentResult { .. }
                        | SealedPayloadV1::TranscriptResponse { .. } => {}
                        SealedPayloadV1::TerminalSnapshotAck { .. }
                        | SealedPayloadV1::ViewerInput { .. }
                        | SealedPayloadV1::AttachmentOffer { .. }
                        | SealedPayloadV1::AttachmentChunk { .. }
                        | SealedPayloadV1::AttachmentFinish { .. }
                        | SealedPayloadV1::FileFetchRequest { .. }
                        | SealedPayloadV1::FileFetchResponse { .. }
                        | SealedPayloadV1::ExecutionCapabilities { .. }
                        | SealedPayloadV1::ExecutionRequest { .. }
                        | SealedPayloadV1::ExecutionEvent { .. }
                        | SealedPayloadV1::CapabilityRequest { .. }
                        | SealedPayloadV1::CapabilityEvent { .. }
                        | SealedPayloadV1::TranscriptRequest { .. } => {
                            return Err(
                                "Live Share host sent a joiner-only encrypted payload".to_owned()
                            );
                        }
                    }
                }
                Message::Ping(payload) => send_ws(socket, Message::Pong(payload)).await?,
                Message::Close(_) => {
                    return Err(
                        "Live Share broker closed during terminal bootstrap".to_owned()
                    );
                }
                Message::Pong(_) | Message::Frame(_) => {}
            }
        }
    })
    .await
    .map_err(|_| "Live Share terminal bootstrap timed out".to_owned())?
}

async fn run_joiner_socket(
    mut socket: HostSocket,
    mut receivers: JoinReceivers,
    route_sequences: RouteSequences,
    inbound_sequences: SequenceTracker,
    terminal_stream: ActiveTerminalStream,
    mut context: JoinRunContext,
) {
    let (file_stage_sender, mut file_stage_receiver) = mpsc::unbounded_channel();
    let mut state = JoinLoopState {
        route_sequences,
        inbound_sequences,
        terminal_stream,
        output_decoder: OutputDecoderV1::awaiting_reset(),
        attachments: JoinAttachmentRuntime::default(),
        file_fetch: None,
        transcripts: HashMap::new(),
    };
    let mut reconnect_pending = VecDeque::new();
    let reason = 'connections: loop {
        let disconnect_reason = run_joiner_loop(
            &mut socket,
            &mut receivers,
            &mut state,
            &context,
            &file_stage_sender,
            &mut file_stage_receiver,
        )
        .await;
        fail_join_file_fetch(
            &mut state.file_fetch,
            disconnect_reason.clone(),
            &context.status,
        );
        // The host answers only the client ID that asked, and a reconnected
        // viewer gets a new one: these answers will never arrive.
        fail_join_transcripts(&mut state.transcripts, &disconnect_reason);
        let session_ended = context.status.lock().map_or(true, |status| {
            matches!(status.phase, JoinSharePhase::Ended(_))
        });
        if joiner_disconnect_is_local(&disconnect_reason) || session_ended {
            state.attachments = JoinAttachmentRuntime::default();
            set_join_attachment(&context.status, None);
            break 'connections disconnect_reason;
        }

        let interrupted_attachment = state.attachments.current.as_ref().map(|current| {
            (
                current.queued.attachment.display_name.clone(),
                current.total_size(),
                attachment_bytes_through(current.acknowledged_chunks, current.total_size()),
            )
        });
        reconnect_pending.extend(state.attachments.into_reconnect_pending());
        if let Some((name, total_bytes, completed_bytes)) = interrupted_attachment {
            set_join_attachment(
                &context.status,
                Some(LiveShareAttachmentDisplay {
                    name,
                    phase: LiveShareAttachmentPhase::Failed(
                        "transfer interrupted; retry this file explicitly".to_owned(),
                    ),
                    completed_bytes,
                    total_bytes,
                }),
            );
        }
        set_join_attachment(&context.status, None);

        match reconnect_joiner_socket(
            &mut receivers,
            &mut file_stage_receiver,
            &context,
            disconnect_reason,
            &mut reconnect_pending,
        )
        .await
        {
            Ok(resumed) => {
                socket = resumed.socket;
                context.client_id = resumed.client_id;
                context.attachment_credit_chunks = resumed.attachment_credit_chunks;
                state = JoinLoopState {
                    route_sequences: resumed.route_sequences,
                    inbound_sequences: resumed.bootstrap.inbound_sequences,
                    terminal_stream: ActiveTerminalStream::from_snapshot_boundary(
                        SnapshotBoundary::new(resumed.bootstrap.base_terminal_seq),
                    ),
                    output_decoder: OutputDecoderV1::awaiting_reset(),
                    attachments: JoinAttachmentRuntime {
                        pending: std::mem::take(&mut reconnect_pending),
                        current: None,
                    },
                    file_fetch: None,
                    transcripts: HashMap::new(),
                };
                set_join_metadata(&context.status, resumed.bootstrap.metadata);
                set_join_active(&context.status);
                if let Err(error) = start_next_join_attachment(
                    &mut socket,
                    &mut state.route_sequences,
                    &mut state.attachments,
                    &context,
                )
                .await
                {
                    reconnect_pending.extend(state.attachments.into_reconnect_pending());
                    break 'connections error;
                }
                crate::redraw_signal::notify();
            }
            Err(final_reason) => break 'connections final_reason,
        }
    };
    fail_join_file_fetch(&mut state.file_fetch, reason.clone(), &context.status);
    fail_join_transcripts(&mut state.transcripts, &reason);
    receivers.transcript.close();
    while let Ok(queued) = receivers.transcript.try_recv() {
        queued.complete(Err(reason.clone()));
    }
    if let Some(first) = reconnect_pending.front() {
        set_join_attachment(
            &context.status,
            Some(LiveShareAttachmentDisplay {
                name: first.attachment.display_name.clone(),
                phase: LiveShareAttachmentPhase::Failed(format!(
                    "relay disconnected; queued upload was not sent ({reason})"
                )),
                completed_bytes: 0,
                total_bytes: u64::try_from(first.attachment.data.len()).unwrap_or(u64::MAX),
            }),
        );
    }
    set_join_ended(&context.status, reason);
}

struct ReconnectedJoiner {
    socket: HostSocket,
    client_id: ClientId,
    attachment_credit_chunks: u32,
    route_sequences: RouteSequences,
    bootstrap: JoinBootstrap,
}

enum JoinReconnectFailure {
    Retry(String),
    End(String),
}

async fn reconnect_joiner_socket(
    receivers: &mut JoinReceivers,
    file_stage_receiver: &mut mpsc::UnboundedReceiver<JoinFileStageCompletion>,
    context: &JoinRunContext,
    initial_reason: String,
    reconnect_pending: &mut VecDeque<QueuedAttachment>,
) -> Result<ReconnectedJoiner, String> {
    let mut attempt = 0_u32;
    let mut retry_delay = Duration::ZERO;
    let mut reason = initial_reason;
    loop {
        attempt = attempt.saturating_add(1);
        set_join_reconnecting(&context.status, attempt, reason.clone());

        if !retry_delay.is_zero() {
            let wait = time::sleep(retry_delay);
            tokio::pin!(wait);
            loop {
                tokio::select! {
                    biased;
                    command = receivers.command.recv() => {
                        handle_join_reconnect_command(command, reconnect_pending)?;
                    }
                    input = receivers.input.recv() => {
                        if input.is_none() {
                            return Err("relay input closed".to_owned());
                        }
                    }
                    Some(queued) = receivers.transcript.recv() => {
                        queued.complete(Err(JOIN_RECONNECTING.to_owned()));
                    }
                    completion = file_stage_receiver.recv() => {
                        cleanup_stale_join_file_completion(completion);
                    }
                    () = &mut wait => break,
                }
            }
        }

        let connect = time::timeout(CONNECT_TIMEOUT, connect_broker(context.broker.as_str()));
        tokio::pin!(connect);
        let connected = loop {
            tokio::select! {
                biased;
                command = receivers.command.recv() => {
                    handle_join_reconnect_command(command, reconnect_pending)?;
                }
                input = receivers.input.recv() => {
                    if input.is_none() {
                        return Err("relay input closed".to_owned());
                    }
                }
                Some(queued) = receivers.transcript.recv() => {
                    queued.complete(Err(JOIN_RECONNECTING.to_owned()));
                }
                completion = file_stage_receiver.recv() => {
                    cleanup_stale_join_file_completion(completion);
                }
                result = &mut connect => break result,
            }
        };
        let mut candidate = match connected {
            Ok(Ok((socket, _response))) => socket,
            Ok(Err(error)) => {
                reason = format!("Live Share broker is unreachable: {error}");
                retry_delay = next_reconnect_delay(retry_delay);
                continue;
            }
            Err(_) => {
                "Live Share broker connection timed out".clone_into(&mut reason);
                retry_delay = next_reconnect_delay(retry_delay);
                continue;
            }
        };

        let handshake_result = {
            let handshake = async {
                send_control(
                    &mut candidate,
                    &ControlFrameV1::Join {
                        protocol_version: SHARE_PROTOCOL_VERSION,
                        sid: context.sid,
                        token: context.token.clone(),
                    },
                )
                .await
                .map_err(JoinReconnectFailure::Retry)?;
                let (client_id, attachment_credit_chunks) =
                    receive_join_ok_for_reconnect(&mut candidate, context.sid).await?;
                let bootstrap = receive_join_bootstrap(
                    &mut candidate,
                    context.sid,
                    &context.room_key,
                    client_id,
                    Some(Arc::clone(&context.terminal)),
                )
                .await
                .map_err(JoinReconnectFailure::Retry)?;
                let mut route_sequences = RouteSequences::new();
                send_joiner_sealed(
                    &mut candidate,
                    &mut route_sequences,
                    &context.room_key,
                    context.sid,
                    client_id,
                    RouteMetadataV1::TerminalSnapshotAck {
                        snapshot_id: bootstrap.snapshot_id,
                        base_terminal_seq: bootstrap.base_terminal_seq,
                    },
                    SealedPayloadV1::TerminalSnapshotAck {
                        snapshot_id: bootstrap.snapshot_id,
                        base_terminal_seq: bootstrap.base_terminal_seq,
                    },
                )
                .await
                .map_err(JoinReconnectFailure::Retry)?;
                Ok::<_, JoinReconnectFailure>((
                    client_id,
                    attachment_credit_chunks,
                    route_sequences,
                    bootstrap,
                ))
            };
            tokio::pin!(handshake);
            loop {
                tokio::select! {
                    biased;
                    command = receivers.command.recv() => {
                        handle_join_reconnect_command(command, reconnect_pending)?;
                    }
                    input = receivers.input.recv() => {
                        if input.is_none() {
                            return Err("relay input closed".to_owned());
                        }
                    }
                    Some(queued) = receivers.transcript.recv() => {
                        queued.complete(Err(JOIN_RECONNECTING.to_owned()));
                    }
                    completion = file_stage_receiver.recv() => {
                        cleanup_stale_join_file_completion(completion);
                    }
                    result = &mut handshake => break result,
                }
            }
        };

        match handshake_result {
            Ok((client_id, attachment_credit_chunks, route_sequences, bootstrap)) => {
                return Ok(ReconnectedJoiner {
                    socket: candidate,
                    client_id,
                    attachment_credit_chunks,
                    route_sequences,
                    bootstrap,
                });
            }
            Err(JoinReconnectFailure::Retry(message)) => {
                reason = message;
                retry_delay = next_reconnect_delay(retry_delay);
            }
            Err(JoinReconnectFailure::End(message)) => return Err(message),
        }
    }
}

fn handle_join_reconnect_command(
    command: Option<JoinCommand>,
    reconnect_pending: &mut VecDeque<QueuedAttachment>,
) -> Result<(), String> {
    match command {
        Some(JoinCommand::QueueAttachments(attachments)) => reconnect_pending.extend(attachments),
        Some(JoinCommand::RequestFile(request)) => {
            request.complete(Err(JOIN_RECONNECTING.to_owned()));
        }
        Some(JoinCommand::Disconnect) => return Err("relay disconnected".to_owned()),
        None => return Err("relay controller closed".to_owned()),
    }
    Ok(())
}

fn cleanup_stale_join_file_completion(completion: Option<JoinFileStageCompletion>) {
    if let Some(JoinFileStageCompletion {
        result: Ok(fetched),
        ..
    }) = completion
    {
        cleanup_staged_file(&fetched.local_path);
    }
}

fn joiner_disconnect_is_local(reason: &str) -> bool {
    matches!(
        reason,
        "relay disconnected" | "relay controller closed" | "relay input closed"
    )
}

async fn receive_join_ok_for_reconnect(
    socket: &mut HostSocket,
    expected_sid: SessionId,
) -> Result<(ClientId, u32), JoinReconnectFailure> {
    time::timeout(CONNECT_TIMEOUT, async {
        loop {
            let message = socket
                .next()
                .await
                .ok_or_else(|| {
                    JoinReconnectFailure::Retry(
                        "Live Share broker closed during viewer reconnect".to_owned(),
                    )
                })?
                .map_err(|error| {
                    JoinReconnectFailure::Retry(format!(
                        "Live Share broker read failed while reconnecting: {error}"
                    ))
                })?;
            match message {
                Message::Text(text) => {
                    let frame =
                        muxdock_share_proto::control::decode(text.as_bytes()).map_err(|_| {
                            JoinReconnectFailure::End(
                                "Live Share broker sent invalid reconnect data".to_owned(),
                            )
                        })?;
                    return match frame {
                        ControlFrameV1::JoinOk {
                            sid,
                            client_id,
                            attachment_credit_chunks,
                        } if sid == expected_sid
                            && (1..=ATTACHMENT_CREDIT_MAX_CHUNKS)
                                .contains(&attachment_credit_chunks) =>
                        {
                            Ok((client_id, attachment_credit_chunks))
                        }
                        ControlFrameV1::Error { code } => {
                            Err(join_reconnect_protocol_failure(code))
                        }
                        _ => Err(JoinReconnectFailure::End(
                            "Live Share broker sent an unexpected reconnect response".to_owned(),
                        )),
                    };
                }
                Message::Ping(payload) => send_ws(socket, Message::Pong(payload))
                    .await
                    .map_err(JoinReconnectFailure::Retry)?,
                Message::Close(_) => {
                    return Err(JoinReconnectFailure::Retry(
                        "Live Share broker closed during viewer reconnect".to_owned(),
                    ));
                }
                Message::Binary(_) | Message::Pong(_) | Message::Frame(_) => {}
            }
        }
    })
    .await
    .map_err(|_| JoinReconnectFailure::Retry("Live Share viewer reconnect timed out".to_owned()))?
}

fn join_reconnect_protocol_failure(code: ProtocolErrorCode) -> JoinReconnectFailure {
    let message = protocol_error_message(code);
    if matches!(
        code,
        ProtocolErrorCode::UnknownRoom
            | ProtocolErrorCode::RoomClosed
            | ProtocolErrorCode::TokenRevoked
            | ProtocolErrorCode::InviteInvalid
            | ProtocolErrorCode::ProtocolMismatch
    ) {
        JoinReconnectFailure::End(message)
    } else {
        JoinReconnectFailure::Retry(message)
    }
}

/// Disconnect reason when the relay stopped answering; the share reconnects.
const RELAY_SILENT: &str = "Live Share relay stopped answering; reconnecting";

fn relay_went_silent(last_inbound: TokioInstant, now: TokioInstant) -> bool {
    now.saturating_duration_since(last_inbound) > LIVENESS_TIMEOUT
}

async fn run_joiner_loop(
    socket: &mut HostSocket,
    receivers: &mut JoinReceivers,
    state: &mut JoinLoopState,
    context: &JoinRunContext,
    file_stage_sender: &mpsc::UnboundedSender<JoinFileStageCompletion>,
    file_stage_receiver: &mut mpsc::UnboundedReceiver<JoinFileStageCompletion>,
) -> String {
    let mut heartbeat =
        time::interval_at(TokioInstant::now() + HEARTBEAT_INTERVAL, HEARTBEAT_INTERVAL);
    // Every relay message, the pong to our ping included, proves the path.
    let mut last_inbound = TokioInstant::now();
    loop {
        tokio::select! {
            command = receivers.command.recv() => {
                match command {
                    Some(JoinCommand::QueueAttachments(batch)) => {
                        if state.attachments.current.is_none()
                            && let Some(first) = batch.first()
                        {
                            set_join_attachment(
                                &context.status,
                                Some(LiveShareAttachmentDisplay {
                                    name: first.attachment.display_name.clone(),
                                    phase: LiveShareAttachmentPhase::Queued,
                                    completed_bytes: 0,
                                    total_bytes: u64::try_from(first.attachment.data.len())
                                        .unwrap_or(u64::MAX),
                                }),
                            );
                        }
                        state.attachments.pending.extend(batch);
                        if let Err(error) = start_next_join_attachment(
                            socket,
                            &mut state.route_sequences,
                            &mut state.attachments,
                            context,
                        ).await {
                            return error;
                        }
                    }
                    Some(JoinCommand::RequestFile(queued)) => {
                        if let Err(error) = start_join_file_fetch(
                            socket,
                            &mut state.route_sequences,
                            &mut state.file_fetch,
                            context,
                            queued,
                        ).await {
                            return error;
                        }
                    }
                    Some(JoinCommand::Disconnect) => {
                        let _close_result = send_ws(socket, Message::Close(None)).await;
                        return "relay disconnected".to_owned();
                    }
                    None => {
                        let _close_result = send_ws(socket, Message::Close(None)).await;
                        return "relay controller closed".to_owned();
                    }
                }
            }
            Some(queued) = receivers.transcript.recv() => {
                if let Err(error) = send_join_transcript_request(
                    socket,
                    state,
                    context,
                    queued,
                ).await {
                    return error;
                }
            }
            input = receivers.input.recv() => {
                let Some(bytes) = input else {
                    let _close_result = send_ws(socket, Message::Close(None)).await;
                    return "relay input closed".to_owned();
                };
                let Ok(plaintext_len) = u32::try_from(bytes.len()) else {
                    return "relay input exceeds the protocol limit".to_owned();
                };
                if let Err(error) = send_joiner_sealed(
                    socket,
                    &mut state.route_sequences,
                    &context.room_key,
                    context.sid,
                    context.client_id,
                    RouteMetadataV1::ViewerInput { plaintext_len },
                    SealedPayloadV1::ViewerInput { bytes },
                ).await {
                    return error;
                }
            }
            message = socket.next() => {
                let message = match message {
                    Some(Ok(message)) => message,
                    Some(Err(error)) => {
                        return format!("Live Share broker read failed: {error}");
                    }
                    None => return "Live Share broker disconnected".to_owned(),
                };
                last_inbound = TokioInstant::now();
                match handle_joiner_message(
                    socket,
                    message,
                    state,
                    context,
                    file_stage_sender,
                ).await {
                    Ok(None) => {}
                    Ok(Some(reason)) => return reason,
                    Err(error) => return error,
                }
            }
            completion = file_stage_receiver.recv() => {
                let Some(completion) = completion else {
                    return "Live Share file staging worker stopped".to_owned();
                };
                if let Err(error) = finish_join_file_stage(
                    socket,
                    &mut state.route_sequences,
                    &mut state.file_fetch,
                    context,
                    completion,
                ).await {
                    return error;
                }
            }
            _ = heartbeat.tick() => {
                if relay_went_silent(last_inbound, TokioInstant::now()) {
                    return RELAY_SILENT.to_owned();
                }
                if let Err(error) = send_control(socket, &ControlFrameV1::Ping).await {
                    return error;
                }
            }
        }
    }
}

async fn handle_joiner_message(
    socket: &mut HostSocket,
    message: Message,
    state: &mut JoinLoopState,
    context: &JoinRunContext,
    file_stage_sender: &mpsc::UnboundedSender<JoinFileStageCompletion>,
) -> Result<Option<String>, String> {
    match message {
        Message::Text(text) => {
            let frame = muxdock_share_proto::control::decode(text.as_bytes())
                .map_err(|_| "Live Share broker sent invalid control data".to_owned())?;
            match frame {
                ControlFrameV1::Closed { sid, reason } if sid == context.sid => {
                    let message = room_closed_message(reason);
                    if reason != RoomCloseReason::HostDisconnected {
                        set_join_ended(&context.status, message.clone());
                    }
                    Ok(Some(message))
                }
                ControlFrameV1::Error { code } if is_attachment_protocol_error(code) => {
                    let current = state.attachments.current.take();
                    if let Some(current) = current {
                        set_join_attachment(
                            &context.status,
                            Some(LiveShareAttachmentDisplay {
                                name: current.queued.attachment.display_name.clone(),
                                phase: LiveShareAttachmentPhase::Failed(protocol_error_message(
                                    code,
                                )),
                                completed_bytes: attachment_bytes_through(
                                    current.acknowledged_chunks,
                                    current.total_size(),
                                ),
                                total_bytes: current.total_size(),
                            }),
                        );
                        start_next_join_attachment(
                            socket,
                            &mut state.route_sequences,
                            &mut state.attachments,
                            context,
                        )
                        .await?;
                    }
                    Ok(None)
                }
                ControlFrameV1::Error { code } => Ok(Some(protocol_error_message(code))),
                ControlFrameV1::Ping => {
                    send_control(socket, &ControlFrameV1::Pong).await?;
                    Ok(None)
                }
                ControlFrameV1::AttachmentAborted {
                    sid,
                    client_id,
                    transfer_id,
                    reason,
                } if sid == context.sid && client_id == context.client_id => {
                    if fail_join_attachment(&mut state.attachments, transfer_id, reason, context) {
                        start_next_join_attachment(
                            socket,
                            &mut state.route_sequences,
                            &mut state.attachments,
                            context,
                        )
                        .await?;
                    } else if state
                        .file_fetch
                        .as_ref()
                        .is_some_and(|fetch| fetch.transfer_id == transfer_id)
                    {
                        fail_join_file_fetch(
                            &mut state.file_fetch,
                            attachment_abort_message(reason),
                            &context.status,
                        );
                    }
                    Ok(None)
                }
                ControlFrameV1::Pong | ControlFrameV1::PresenceChanged { .. } => Ok(None),
                _ => Err(
                    "Live Share broker sent control data for a different room or role".to_owned(),
                ),
            }
        }
        Message::Binary(frame) => {
            match handle_joiner_binary(
                &frame,
                &mut state.inbound_sequences,
                &mut state.terminal_stream,
                &mut state.output_decoder,
                context,
            )? {
                JoinerBinaryAction::None => {}
                JoinerBinaryAction::AttachmentAck {
                    transfer_id,
                    next_chunk_index,
                    credit_chunks,
                } => {
                    send_join_attachment_window(
                        socket,
                        &mut state.route_sequences,
                        &mut state.attachments,
                        context,
                        transfer_id,
                        next_chunk_index,
                        credit_chunks,
                    )
                    .await?;
                }
                JoinerBinaryAction::AttachmentResult {
                    transfer_id,
                    result,
                } => {
                    finish_join_attachment(&mut state.attachments, transfer_id, &result, context)?;
                    start_next_join_attachment(
                        socket,
                        &mut state.route_sequences,
                        &mut state.attachments,
                        context,
                    )
                    .await?;
                }
                JoinerBinaryAction::FileFetchResponse {
                    transfer_id,
                    response,
                } => {
                    handle_join_file_fetch_response(
                        socket,
                        &mut state.route_sequences,
                        &mut state.file_fetch,
                        context,
                        transfer_id,
                        response,
                    )
                    .await?;
                }
                JoinerBinaryAction::FileFetchChunk {
                    transfer_id,
                    chunk_index,
                    bytes,
                } => {
                    handle_join_file_fetch_chunk(
                        socket,
                        &mut state.route_sequences,
                        &mut state.file_fetch,
                        context,
                        transfer_id,
                        chunk_index,
                        bytes,
                    )
                    .await?;
                }
                JoinerBinaryAction::FileFetchFinish {
                    transfer_id,
                    total_size,
                    total_chunks,
                    sha256,
                } => {
                    handle_join_file_fetch_finish(
                        socket,
                        &mut state.route_sequences,
                        &mut state.file_fetch,
                        context,
                        file_stage_sender,
                        transfer_id,
                        total_size,
                        total_chunks,
                        sha256,
                    )
                    .await?;
                }
                JoinerBinaryAction::TranscriptResponse(response) => {
                    // An answer to a request this loop no longer holds (it
                    // was failed already) is dropped.
                    if let Some(queued) = state.transcripts.remove(&response.request_id) {
                        queued.complete(Ok(transcript_reply_from_wire(response)));
                    }
                }
            }
            Ok(None)
        }
        Message::Ping(payload) => {
            send_ws(socket, Message::Pong(payload)).await?;
            Ok(None)
        }
        Message::Close(_) => Ok(Some("Live Share broker disconnected".to_owned())),
        Message::Pong(_) | Message::Frame(_) => Ok(None),
    }
}

fn handle_joiner_binary(
    frame: &[u8],
    inbound_sequences: &mut SequenceTracker,
    terminal_stream: &mut ActiveTerminalStream,
    output_decoder: &mut OutputDecoderV1,
    context: &JoinRunContext,
) -> Result<JoinerBinaryAction, String> {
    let envelope = sealed::decode(frame)
        .map_err(|_| "Live Share broker sent an invalid encrypted frame".to_owned())?;
    let payload = sealed::open(
        &context.room_key,
        context.sid,
        Recipient::Joiner(context.client_id),
        inbound_sequences,
        &envelope,
    )
    .map_err(|_| "Live Share encrypted frame authentication failed".to_owned())?;
    match payload {
        SealedPayloadV1::HostOutput {
            terminal_seq,
            reset,
            decoded_len,
            bytes,
        } => {
            terminal_stream
                .accept(SequencedTerminalEvent::new(
                    terminal_seq,
                    TerminalEventKind::HostOutput,
                ))
                .map_err(|error| format!("Live Share terminal stream is out of order: {error}"))?;
            let bytes = output_decoder
                .decode(reset, decoded_len, &bytes)
                .map_err(|error| format!("Live Share terminal output is unreadable: {error}"))?;
            match context.terminal.apply_relay_output_classified(&bytes) {
                crate::session::FeedNotification::None => {}
                crate::session::FeedNotification::RoutineVisual => {
                    // Relay viewers are already paying the network round trip
                    // for each host echo. Do not add the high-cost local
                    // terminal cadence on top of it: that made ordinary
                    // typing and Backspace appear to arrive late on large
                    // windows. The host output frame is already bounded and
                    // ordered, so waking the visible viewer immediately is
                    // the responsive path here.
                    crate::redraw_signal::notify_render_now();
                }
                crate::session::FeedNotification::CoalescedSemantic => {
                    crate::redraw_signal::notify();
                }
                crate::session::FeedNotification::UrgentSemantic => {
                    crate::redraw_signal::notify();
                }
            }
            Ok(JoinerBinaryAction::None)
        }
        SealedPayloadV1::TerminalResize {
            terminal_seq,
            cols,
            rows,
        } => {
            terminal_stream
                .accept(SequencedTerminalEvent::new(
                    terminal_seq,
                    TerminalEventKind::TerminalResize,
                ))
                .map_err(|error| format!("Live Share terminal stream is out of order: {error}"))?;
            if context.terminal.apply_relay_resize(cols, rows) {
                crate::redraw_signal::notify();
            }
            Ok(JoinerBinaryAction::None)
        }
        SealedPayloadV1::AttachmentAck {
            transfer_id,
            next_chunk_index,
            credit_chunks,
        } => Ok(JoinerBinaryAction::AttachmentAck {
            transfer_id,
            next_chunk_index,
            credit_chunks,
        }),
        SealedPayloadV1::AttachmentResult {
            transfer_id,
            result,
        } => Ok(JoinerBinaryAction::AttachmentResult {
            transfer_id,
            result,
        }),
        SealedPayloadV1::FileFetchResponse {
            transfer_id,
            response,
        } => Ok(JoinerBinaryAction::FileFetchResponse {
            transfer_id,
            response,
        }),
        SealedPayloadV1::AttachmentChunk {
            transfer_id,
            chunk_index,
            bytes,
        } => Ok(JoinerBinaryAction::FileFetchChunk {
            transfer_id,
            chunk_index,
            bytes,
        }),
        SealedPayloadV1::AttachmentFinish {
            transfer_id,
            total_size,
            total_chunks,
            sha256,
        } => Ok(JoinerBinaryAction::FileFetchFinish {
            transfer_id,
            total_size,
            total_chunks,
            sha256,
        }),
        SealedPayloadV1::SessionInfo { metadata, .. } => {
            set_join_metadata(&context.status, metadata_from_wire(*metadata));
            Ok(JoinerBinaryAction::None)
        }
        SealedPayloadV1::TranscriptResponse { response } => {
            Ok(JoinerBinaryAction::TranscriptResponse(response))
        }
        SealedPayloadV1::TerminalSnapshotBegin { .. }
        | SealedPayloadV1::TerminalSnapshotChunk { .. }
        | SealedPayloadV1::TerminalSnapshotFinish { .. } => {
            Err("Live Share host restarted terminal bootstrap unexpectedly".to_owned())
        }
        SealedPayloadV1::TerminalSnapshotAck { .. }
        | SealedPayloadV1::ViewerInput { .. }
        | SealedPayloadV1::AttachmentOffer { .. }
        | SealedPayloadV1::FileFetchRequest { .. }
        | SealedPayloadV1::ExecutionCapabilities { .. }
        | SealedPayloadV1::ExecutionRequest { .. }
        | SealedPayloadV1::ExecutionEvent { .. }
        | SealedPayloadV1::CapabilityRequest { .. }
        | SealedPayloadV1::CapabilityEvent { .. }
        | SealedPayloadV1::TranscriptRequest { .. } => {
            Err("Live Share host sent a joiner-only encrypted payload".to_owned())
        }
    }
}

fn file_fetch_kind_for_token(kind: TokenKind) -> Result<FileFetchKindV1, String> {
    match kind {
        TokenKind::WebUrl => Err("web links cannot be fetched from a Live Share host".to_owned()),
        TokenKind::SandboxUri => Err("sandbox links require a direct SSH session".to_owned()),
        TokenKind::FileUri => Ok(FileFetchKindV1::FileUri),
        TokenKind::AbsWindows => Ok(FileFetchKindV1::AbsWindows),
        TokenKind::AbsPosix => Ok(FileFetchKindV1::AbsPosix),
        TokenKind::Tilde => Ok(FileFetchKindV1::Tilde),
        TokenKind::Relative => Ok(FileFetchKindV1::Relative),
        TokenKind::Filename => Ok(FileFetchKindV1::Filename),
    }
}

fn token_kind_for_file_fetch(kind: FileFetchKindV1) -> TokenKind {
    match kind {
        FileFetchKindV1::FileUri => TokenKind::FileUri,
        FileFetchKindV1::AbsWindows => TokenKind::AbsWindows,
        FileFetchKindV1::AbsPosix => TokenKind::AbsPosix,
        FileFetchKindV1::Tilde => TokenKind::Tilde,
        FileFetchKindV1::Relative => TokenKind::Relative,
        FileFetchKindV1::Filename => TokenKind::Filename,
    }
}

async fn start_join_file_fetch(
    socket: &mut HostSocket,
    route_sequences: &mut RouteSequences,
    file_fetch: &mut Option<IncomingFileFetch>,
    context: &JoinRunContext,
    queued: QueuedFileFetch,
) -> Result<(), String> {
    if file_fetch.is_some() {
        queued.complete(Err(
            "another Live Share file fetch is already active".to_owned()
        ));
        return Ok(());
    }
    let Ok(transfer_id) = TransferId::generate() else {
        queued.complete(Err("could not generate a file-fetch transfer ID".to_owned()));
        return Ok(());
    };
    let kind = match file_fetch_kind_for_token(queued.token.kind) {
        Ok(kind) => kind,
        Err(error) => {
            queued.complete(Err(error));
            return Ok(());
        }
    };
    let text = queued.token.text.clone();
    set_join_file_fetch(
        &context.status,
        Some(LiveShareFileFetchDisplay {
            name: text.clone(),
            phase: LiveShareFileFetchPhase::Requested,
            completed_bytes: 0,
            total_bytes: 0,
        }),
    );
    *file_fetch = Some(IncomingFileFetch {
        transfer_id,
        queued,
        state: IncomingFileFetchState::WaitingForHost,
    });
    send_joiner_sealed(
        socket,
        route_sequences,
        &context.room_key,
        context.sid,
        context.client_id,
        RouteMetadataV1::FileFetchRequest { transfer_id },
        SealedPayloadV1::FileFetchRequest {
            transfer_id,
            kind,
            text,
        },
    )
    .await
}

async fn handle_join_file_fetch_response(
    socket: &mut HostSocket,
    route_sequences: &mut RouteSequences,
    file_fetch: &mut Option<IncomingFileFetch>,
    context: &JoinRunContext,
    transfer_id: TransferId,
    response: FileFetchResponseV1,
) -> Result<(), String> {
    let current = file_fetch
        .as_mut()
        .ok_or_else(|| "Live Share host answered an unknown file fetch".to_owned())?;
    if current.transfer_id != transfer_id
        || !matches!(current.state, IncomingFileFetchState::WaitingForHost)
    {
        return Err("Live Share host answered the wrong file fetch".to_owned());
    }
    match response {
        FileFetchResponseV1::Rejected { reason } => {
            fail_join_file_fetch(
                file_fetch,
                attachment_abort_message(reason),
                &context.status,
            );
            Ok(())
        }
        FileFetchResponseV1::Offered {
            declared_size,
            display_name,
            mime: _,
        } => {
            let display_name = sanitize_attachment_name(&display_name);
            let rejected = if declared_size > ATTACHMENT_MAX_BYTES {
                Some((
                    AttachmentAbortReason::TooLarge,
                    format!(
                        "host file exceeds the {} MiB limit",
                        ATTACHMENT_MAX_BYTES / (1024 * 1024)
                    ),
                ))
            } else if !muxdock_core::pathopen::is_recognized_safe(&display_name) {
                Some((
                    AttachmentAbortReason::UnsafeType,
                    "host file type is not safe to open".to_owned(),
                ))
            } else {
                None
            };
            if let Some((reason, detail)) = rejected {
                send_join_file_fetch_result(
                    socket,
                    route_sequences,
                    context,
                    transfer_id,
                    AttachmentResultV1::Rejected { reason },
                )
                .await?;
                fail_join_file_fetch(file_fetch, detail, &context.status);
                return Ok(());
            }
            let capacity = usize::try_from(declared_size)
                .map_err(|_| "host file size cannot fit in memory".to_owned())?;
            let total_chunks = attachment_total_chunks(capacity)?;
            current.state = IncomingFileFetchState::Receiving {
                display_name: display_name.clone(),
                declared_size,
                total_chunks,
                next_chunk_index: 0,
                bytes: Vec::with_capacity(capacity),
                invalid_reason: None,
            };
            set_join_file_fetch(
                &context.status,
                Some(LiveShareFileFetchDisplay {
                    name: display_name,
                    phase: LiveShareFileFetchPhase::Receiving,
                    completed_bytes: 0,
                    total_bytes: declared_size,
                }),
            );
            send_join_file_fetch_ack(
                socket,
                route_sequences,
                context,
                transfer_id,
                0,
                context.attachment_credit_chunks.min(total_chunks),
            )
            .await
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn handle_join_file_fetch_chunk(
    socket: &mut HostSocket,
    route_sequences: &mut RouteSequences,
    file_fetch: &mut Option<IncomingFileFetch>,
    context: &JoinRunContext,
    transfer_id: TransferId,
    chunk_index: u32,
    chunk: Vec<u8>,
) -> Result<(), String> {
    let current = file_fetch
        .as_mut()
        .ok_or_else(|| "Live Share host sent a chunk for an unknown file fetch".to_owned())?;
    if current.transfer_id != transfer_id {
        return Err("Live Share host changed file-fetch transfer ID".to_owned());
    }
    let IncomingFileFetchState::Receiving {
        display_name,
        declared_size,
        total_chunks,
        next_chunk_index,
        bytes,
        invalid_reason,
    } = &mut current.state
    else {
        return Err("Live Share host sent file data before offering it".to_owned());
    };
    let remaining = usize::try_from(
        declared_size.saturating_sub(u64::try_from(bytes.len()).unwrap_or(u64::MAX)),
    )
    .unwrap_or(0);
    let expected_len = remaining.min(BULK_CHUNK_MAX_BYTES);
    if chunk_index != *next_chunk_index || chunk.len() != expected_len {
        invalid_reason.get_or_insert(AttachmentAbortReason::InvalidChunk);
    }
    if chunk.len() <= remaining {
        bytes.extend_from_slice(&chunk);
    }
    *next_chunk_index = next_chunk_index
        .checked_add(1)
        .ok_or_else(|| "file-fetch chunk sequence is exhausted".to_owned())?;
    let next = *next_chunk_index;
    let credit = context
        .attachment_credit_chunks
        .min(total_chunks.saturating_sub(next));
    set_join_file_fetch(
        &context.status,
        Some(LiveShareFileFetchDisplay {
            name: display_name.clone(),
            phase: LiveShareFileFetchPhase::Receiving,
            completed_bytes: u64::try_from(bytes.len()).unwrap_or(u64::MAX),
            total_bytes: *declared_size,
        }),
    );
    send_join_file_fetch_ack(socket, route_sequences, context, transfer_id, next, credit).await
}

#[allow(clippy::too_many_arguments)]
async fn handle_join_file_fetch_finish(
    socket: &mut HostSocket,
    route_sequences: &mut RouteSequences,
    file_fetch: &mut Option<IncomingFileFetch>,
    context: &JoinRunContext,
    file_stage_sender: &mpsc::UnboundedSender<JoinFileStageCompletion>,
    transfer_id: TransferId,
    total_size: u64,
    total_chunks: u32,
    sha256: [u8; 32],
) -> Result<(), String> {
    let current = file_fetch
        .take()
        .ok_or_else(|| "Live Share host finished an unknown file fetch".to_owned())?;
    if current.transfer_id != transfer_id {
        *file_fetch = Some(current);
        return Err("Live Share host finished the wrong file fetch".to_owned());
    }
    let IncomingFileFetchState::Receiving {
        display_name,
        declared_size,
        total_chunks: expected_chunks,
        next_chunk_index,
        bytes,
        invalid_reason,
    } = current.state
    else {
        *file_fetch = Some(current);
        return Err("Live Share host finished file data before offering it".to_owned());
    };
    let computed_sha: [u8; 32] = Sha256::digest(&bytes).into();
    let reason = invalid_reason.or_else(|| {
        (total_size != declared_size
            || total_chunks != expected_chunks
            || next_chunk_index != expected_chunks
            || u64::try_from(bytes.len()).ok() != Some(declared_size))
        .then_some(AttachmentAbortReason::InvalidMetadata)
    });
    let reason = reason
        .or_else(|| (computed_sha != sha256).then_some(AttachmentAbortReason::IntegrityMismatch));
    if let Some(reason) = reason {
        send_join_file_fetch_result(
            socket,
            route_sequences,
            context,
            transfer_id,
            AttachmentResultV1::Rejected { reason },
        )
        .await?;
        let detail = attachment_abort_message(reason);
        set_join_file_fetch(
            &context.status,
            Some(LiveShareFileFetchDisplay {
                name: display_name,
                phase: LiveShareFileFetchPhase::Failed(detail.clone()),
                completed_bytes: u64::try_from(bytes.len()).unwrap_or(u64::MAX),
                total_bytes: declared_size,
            }),
        );
        current.queued.complete(Err(detail));
        return Ok(());
    }

    set_join_file_fetch(
        &context.status,
        Some(LiveShareFileFetchDisplay {
            name: display_name.clone(),
            phase: LiveShareFileFetchPhase::Verifying,
            completed_bytes: declared_size,
            total_bytes: declared_size,
        }),
    );
    let queued = current.queued;
    *file_fetch = Some(IncomingFileFetch {
        transfer_id,
        queued,
        state: IncomingFileFetchState::Staging {
            display_name: display_name.clone(),
            declared_size,
        },
    });
    let sid = context.sid;
    let file_staging_root = context.file_staging_root.clone();
    let completion_sender = file_stage_sender.clone();
    let _task = tokio::task::spawn_blocking(move || {
        let result = file_staging_root.as_deref().map_or_else(
            || stage_live_share_file(sid, transfer_id, &display_name, &bytes),
            |root| stage_live_share_file_at(root, sid, transfer_id, &display_name, &bytes),
        );
        if let Err(error) = completion_sender.send(JoinFileStageCompletion {
            transfer_id,
            result,
        }) && let Ok(fetched) = error.0.result
        {
            cleanup_staged_file(&fetched.local_path);
        }
    });
    Ok(())
}

async fn finish_join_file_stage(
    socket: &mut HostSocket,
    route_sequences: &mut RouteSequences,
    file_fetch: &mut Option<IncomingFileFetch>,
    context: &JoinRunContext,
    completion: JoinFileStageCompletion,
) -> Result<(), String> {
    let Some(current) = take_current_join_file_stage(file_fetch, &completion)? else {
        return Ok(());
    };
    let IncomingFileFetchState::Staging {
        display_name,
        declared_size,
    } = current.state
    else {
        if let Ok(fetched) = completion.result {
            cleanup_staged_file(&fetched.local_path);
        }
        *file_fetch = Some(current);
        return Err("file staging completed before the download finished".to_owned());
    };
    match completion.result {
        Ok(fetched) => {
            if let Err(error) = send_join_file_fetch_result(
                socket,
                route_sequences,
                context,
                completion.transfer_id,
                AttachmentResultV1::Accepted {
                    reference: "downloaded".to_owned(),
                },
            )
            .await
            {
                cleanup_staged_file(&fetched.local_path);
                current.queued.complete(Err(error.clone()));
                return Err(error);
            }
            set_join_file_fetch(
                &context.status,
                Some(LiveShareFileFetchDisplay {
                    name: display_name,
                    phase: LiveShareFileFetchPhase::Completed,
                    completed_bytes: declared_size,
                    total_bytes: declared_size,
                }),
            );
            current.queued.complete(Ok(fetched));
        }
        Err(detail) => {
            send_join_file_fetch_result(
                socket,
                route_sequences,
                context,
                completion.transfer_id,
                AttachmentResultV1::Rejected {
                    reason: AttachmentAbortReason::StagingFailed,
                },
            )
            .await?;
            set_join_file_fetch(
                &context.status,
                Some(LiveShareFileFetchDisplay {
                    name: display_name,
                    phase: LiveShareFileFetchPhase::Failed(detail.clone()),
                    completed_bytes: declared_size,
                    total_bytes: declared_size,
                }),
            );
            current.queued.complete(Err(detail));
        }
    }
    Ok(())
}

async fn send_join_file_fetch_ack(
    socket: &mut HostSocket,
    route_sequences: &mut RouteSequences,
    context: &JoinRunContext,
    transfer_id: TransferId,
    next_chunk_index: u32,
    credit_chunks: u32,
) -> Result<(), String> {
    send_joiner_sealed(
        socket,
        route_sequences,
        &context.room_key,
        context.sid,
        context.client_id,
        RouteMetadataV1::AttachmentAck {
            transfer_id,
            client_id: context.client_id,
            next_chunk_index,
            credit_chunks,
        },
        SealedPayloadV1::AttachmentAck {
            transfer_id,
            next_chunk_index,
            credit_chunks,
        },
    )
    .await
}

async fn send_join_file_fetch_result(
    socket: &mut HostSocket,
    route_sequences: &mut RouteSequences,
    context: &JoinRunContext,
    transfer_id: TransferId,
    result: AttachmentResultV1,
) -> Result<(), String> {
    send_joiner_sealed(
        socket,
        route_sequences,
        &context.room_key,
        context.sid,
        context.client_id,
        RouteMetadataV1::AttachmentResult {
            transfer_id,
            client_id: context.client_id,
        },
        SealedPayloadV1::AttachmentResult {
            transfer_id,
            result,
        },
    )
    .await
}

fn fail_join_file_fetch(
    file_fetch: &mut Option<IncomingFileFetch>,
    detail: String,
    status: &Arc<Mutex<JoinShareStatus>>,
) {
    let Some(current) = file_fetch.take() else {
        return;
    };
    let (name, completed_bytes, total_bytes) = match &current.state {
        IncomingFileFetchState::WaitingForHost => (current.queued.token.text.clone(), 0, 0),
        IncomingFileFetchState::Receiving {
            display_name,
            declared_size,
            bytes,
            ..
        } => (
            display_name.clone(),
            u64::try_from(bytes.len()).unwrap_or(u64::MAX),
            *declared_size,
        ),
        IncomingFileFetchState::Staging {
            display_name,
            declared_size,
        } => (display_name.clone(), *declared_size, *declared_size),
    };
    set_join_file_fetch(
        status,
        Some(LiveShareFileFetchDisplay {
            name,
            phase: LiveShareFileFetchPhase::Failed(detail.clone()),
            completed_bytes,
            total_bytes,
        }),
    );
    current.queued.complete(Err(detail));
}

/// Send one Session Connect transcript request and hold it until the host
/// answers or the connection ends (ADR-0287).
async fn send_join_transcript_request(
    socket: &mut HostSocket,
    state: &mut JoinLoopState,
    context: &JoinRunContext,
    queued: QueuedTranscriptRequest,
) -> Result<(), String> {
    forget_abandoned_transcripts(&mut state.transcripts);
    if queued.completion.is_closed() {
        return Ok(());
    }
    let request = queued.request.clone();
    // Held before sending, so a failed send fails it with the loop's reason.
    state.transcripts.insert(request.request_id, queued);
    send_joiner_sealed(
        socket,
        &mut state.route_sequences,
        &context.room_key,
        context.sid,
        context.client_id,
        RouteMetadataV1::TranscriptRequest,
        SealedPayloadV1::TranscriptRequest { request },
    )
    .await
}

/// Free the slots of requests whose caller gave up (Session Connect times a
/// request out). An answer the relay never brings, such as a request the
/// broker refused, would otherwise hold its slot until the next reconnect.
fn forget_abandoned_transcripts(transcripts: &mut HashMap<RequestId, QueuedTranscriptRequest>) {
    transcripts.retain(|_, pending| !pending.completion.is_closed());
}

fn fail_join_transcripts(
    transcripts: &mut HashMap<RequestId, QueuedTranscriptRequest>,
    reason: &str,
) {
    for (_, queued) in transcripts.drain() {
        queued.complete(Err(reason.to_owned()));
    }
}

fn status_hint_from_wire(status: AgentStatusV1) -> StatusHint {
    match status {
        AgentStatusV1::Idle => StatusHint::Idle,
        AgentStatusV1::Busy => StatusHint::Running,
        AgentStatusV1::Waiting => StatusHint::Waiting,
    }
}

const fn status_hint_to_wire(status: StatusHint) -> AgentStatusV1 {
    match status {
        StatusHint::Idle => AgentStatusV1::Idle,
        StatusHint::Running => AgentStatusV1::Busy,
        StatusHint::Waiting => AgentStatusV1::Waiting,
    }
}

fn transcript_reply_from_wire(response: TranscriptResponseV1) -> TranscriptReply {
    TranscriptReply {
        binding: response.binding,
        status: response.status.map(status_hint_from_wire),
        input_idle_ms: response.input_idle_ms,
        read: match response.read {
            TranscriptReadV1::Bytes { file_len, bytes } => RelayRead::Bytes { file_len, bytes },
            TranscriptReadV1::Missing => RelayRead::Missing,
            TranscriptReadV1::Unbound => RelayRead::Unbound,
            TranscriptReadV1::BindingChanged => RelayRead::BindingChanged,
            TranscriptReadV1::Failed { reason } => RelayRead::Failed(reason),
        },
    }
}

async fn start_next_join_attachment(
    socket: &mut HostSocket,
    route_sequences: &mut RouteSequences,
    attachments: &mut JoinAttachmentRuntime,
    context: &JoinRunContext,
) -> Result<(), String> {
    if attachments.current.is_some() {
        return Ok(());
    }
    let Some(queued) = attachments.pending.pop_front() else {
        return Ok(());
    };
    let outgoing = OutgoingAttachment::new(queued)?;
    let transfer_id = outgoing.transfer_id;
    let declared_size = outgoing.total_size();
    let display_name = outgoing.queued.attachment.display_name.clone();
    let kind = outgoing.queued.attachment.kind;
    let mime = outgoing.queued.attachment.mime.clone();
    set_join_attachment(
        &context.status,
        Some(LiveShareAttachmentDisplay {
            name: display_name.clone(),
            phase: LiveShareAttachmentPhase::WaitingForHost,
            completed_bytes: 0,
            total_bytes: declared_size,
        }),
    );
    attachments.current = Some(outgoing);
    send_joiner_sealed(
        socket,
        route_sequences,
        &context.room_key,
        context.sid,
        context.client_id,
        RouteMetadataV1::AttachmentOffer {
            transfer_id,
            declared_size,
        },
        SealedPayloadV1::AttachmentOffer {
            transfer_id,
            kind,
            declared_size,
            display_name,
            mime,
        },
    )
    .await
}

async fn send_join_attachment_window(
    socket: &mut HostSocket,
    route_sequences: &mut RouteSequences,
    attachments: &mut JoinAttachmentRuntime,
    context: &JoinRunContext,
    transfer_id: TransferId,
    next_chunk_index: u32,
    credit_chunks: u32,
) -> Result<(), String> {
    let current = attachments
        .current
        .as_mut()
        .ok_or_else(|| "Live Share host acknowledged an unknown attachment".to_owned())?;
    if current.transfer_id != transfer_id
        || current.finish_sent
        || next_chunk_index < current.acknowledged_chunks
        || next_chunk_index > current.sent_chunks
        || credit_chunks > ATTACHMENT_CREDIT_MAX_CHUNKS
    {
        return Err("Live Share host sent an invalid attachment acknowledgement".to_owned());
    }
    let credit_end = next_chunk_index
        .checked_add(credit_chunks)
        .ok_or_else(|| "Live Share host sent an invalid attachment window".to_owned())?;
    if credit_end > current.total_chunks || credit_end < current.sent_chunks {
        return Err("Live Share host sent an invalid attachment window".to_owned());
    }
    current.acknowledged_chunks = next_chunk_index;

    while current.sent_chunks < credit_end {
        let chunk_index = current.sent_chunks;
        let start = usize::try_from(chunk_index)
            .ok()
            .and_then(|index| index.checked_mul(BULK_CHUNK_MAX_BYTES))
            .ok_or_else(|| "attachment chunk offset overflowed".to_owned())?;
        let end = start
            .saturating_add(BULK_CHUNK_MAX_BYTES)
            .min(current.queued.attachment.data.len());
        let bytes = current.queued.attachment.data[start..end].to_vec();
        let plaintext_len =
            u32::try_from(bytes.len()).map_err(|_| "attachment chunk is too large".to_owned())?;
        send_joiner_sealed(
            socket,
            route_sequences,
            &context.room_key,
            context.sid,
            context.client_id,
            RouteMetadataV1::AttachmentChunk {
                transfer_id,
                client_id: context.client_id,
                chunk_index,
                plaintext_len,
            },
            SealedPayloadV1::AttachmentChunk {
                transfer_id,
                chunk_index,
                bytes,
            },
        )
        .await?;
        current.sent_chunks = current
            .sent_chunks
            .checked_add(1)
            .ok_or_else(|| "attachment chunk sequence is exhausted".to_owned())?;
        set_join_attachment(
            &context.status,
            Some(LiveShareAttachmentDisplay {
                name: current.queued.attachment.display_name.clone(),
                phase: LiveShareAttachmentPhase::Sending,
                completed_bytes: attachment_bytes_through(
                    current.sent_chunks,
                    current.total_size(),
                ),
                total_bytes: current.total_size(),
            }),
        );
    }

    if current.acknowledged_chunks == current.total_chunks
        && current.sent_chunks == current.total_chunks
    {
        send_joiner_sealed(
            socket,
            route_sequences,
            &context.room_key,
            context.sid,
            context.client_id,
            RouteMetadataV1::AttachmentFinish {
                transfer_id,
                client_id: context.client_id,
            },
            SealedPayloadV1::AttachmentFinish {
                transfer_id,
                total_size: current.total_size(),
                total_chunks: current.total_chunks,
                sha256: current.sha256,
            },
        )
        .await?;
        current.finish_sent = true;
        set_join_attachment(
            &context.status,
            Some(LiveShareAttachmentDisplay {
                name: current.queued.attachment.display_name.clone(),
                phase: LiveShareAttachmentPhase::Processing,
                completed_bytes: current.total_size(),
                total_bytes: current.total_size(),
            }),
        );
    }
    Ok(())
}

fn finish_join_attachment(
    attachments: &mut JoinAttachmentRuntime,
    transfer_id: TransferId,
    result: &AttachmentResultV1,
    context: &JoinRunContext,
) -> Result<(), String> {
    let Some(current) = attachments.current.as_ref() else {
        return Err("Live Share host completed an unknown attachment".to_owned());
    };
    if current.transfer_id != transfer_id || !current.finish_sent {
        return Err("Live Share host completed the wrong attachment".to_owned());
    }
    let display = LiveShareAttachmentDisplay {
        name: current.queued.attachment.display_name.clone(),
        phase: match result {
            AttachmentResultV1::Accepted { .. } => LiveShareAttachmentPhase::Completed,
            AttachmentResultV1::Rejected { reason } => {
                LiveShareAttachmentPhase::Failed(attachment_abort_message(*reason))
            }
        },
        completed_bytes: current.total_size(),
        total_bytes: current.total_size(),
    };
    attachments.current = None;
    set_join_attachment(&context.status, Some(display));
    Ok(())
}

fn fail_join_attachment(
    attachments: &mut JoinAttachmentRuntime,
    transfer_id: TransferId,
    reason: AttachmentAbortReason,
    context: &JoinRunContext,
) -> bool {
    let Some(current) = attachments.current.as_ref() else {
        return false;
    };
    if current.transfer_id != transfer_id {
        return false;
    }
    let display = LiveShareAttachmentDisplay {
        name: current.queued.attachment.display_name.clone(),
        phase: LiveShareAttachmentPhase::Failed(join_attachment_failure_message(
            reason,
            current.finish_sent,
        )),
        completed_bytes: attachment_bytes_through(
            current.acknowledged_chunks,
            current.total_size(),
        ),
        total_bytes: current.total_size(),
    };
    attachments.current = None;
    set_join_attachment(&context.status, Some(display));
    true
}

async fn send_joiner_sealed(
    socket: &mut HostSocket,
    route_sequences: &mut RouteSequences,
    room_key: &RoomKey,
    sid: SessionId,
    client_id: ClientId,
    metadata: RouteMetadataV1,
    payload: SealedPayloadV1,
) -> Result<(), String> {
    let route_seq = route_sequences.next(metadata.route())?;
    let envelope = sealed::seal(
        room_key,
        sid,
        SenderId::Joiner(client_id),
        route_seq,
        metadata,
        &payload,
    )
    .map_err(|error| format!("could not encrypt Live Share data: {error}"))?;
    let encoded = sealed::encode(&envelope)
        .map_err(|error| format!("could not encode Live Share data: {error}"))?;
    send_ws(socket, Message::Binary(encoded.into())).await
}

fn ended_display(message: &str) -> HostShareDisplay {
    HostShareDisplay {
        phase: HostSharePhase::Ended(message.to_owned()),
        viewer_count: 0,
        active_viewer_count: 0,
        attachment: None,
        last_attachment_error: None,
        file_fetch: None,
    }
}

fn take_current_join_file_stage(
    file_fetch: &mut Option<IncomingFileFetch>,
    completion: &JoinFileStageCompletion,
) -> Result<Option<IncomingFileFetch>, String> {
    let Some(current) = file_fetch.take() else {
        if let Ok(fetched) = &completion.result {
            cleanup_staged_file(&fetched.local_path);
        }
        // A broker timeout or peer abort can clear the transfer while the
        // blocking staging worker is still finishing. Its completion is stale,
        // not a relay protocol violation.
        return Ok(None);
    };
    if current.transfer_id != completion.transfer_id {
        if let Ok(fetched) = &completion.result {
            cleanup_staged_file(&fetched.local_path);
        }
        // Preserve a newer request that started after the old transfer was
        // aborted. Letting this stale completion escape as an error would tear
        // down the otherwise healthy Live Share session.
        *file_fetch = Some(current);
        return Ok(None);
    }
    if !matches!(&current.state, IncomingFileFetchState::Staging { .. }) {
        if let Ok(fetched) = &completion.result {
            cleanup_staged_file(&fetched.local_path);
        }
        *file_fetch = Some(current);
        return Err("file staging completed before the download finished".to_owned());
    }
    Ok(Some(current))
}

pub enum HostTerminalOutbound {
    Output {
        terminal_seq: TerminalSeq,
        /// The first output after a snapshot cut or a share start (ADR-0257).
        reset: bool,
        bytes: Vec<u8>,
    },
    Resize {
        terminal_seq: TerminalSeq,
        cols: u16,
        rows: u16,
    },
    Snapshot {
        client_id: ClientId,
        base_terminal_seq: TerminalSeq,
        encoded: EncodedSnapshotV1,
    },
}

impl HostTerminalOutbound {
    const fn terminal_seq(&self) -> Option<TerminalSeq> {
        match self {
            Self::Output { terminal_seq, .. } | Self::Resize { terminal_seq, .. } => {
                Some(*terminal_seq)
            }
            Self::Snapshot { .. } => None,
        }
    }
}

enum HostCommand {
    RotateInvite,
    UpdateMetadata(Box<SessionMetadataV1>),
    /// End the share and close its room: the link stops working.
    Stop,
    /// Disconnect and leave the room suspended on the relay, so the same
    /// Agent session can take it back after a restart (ADR-0293).
    Leave,
}

struct IncomingAttachment {
    client_id: ClientId,
    transfer_id: TransferId,
    display_name: String,
    declared_size: u64,
    total_chunks: u32,
    next_chunk_index: u32,
    bytes: Vec<u8>,
    invalid_reason: Option<AttachmentAbortReason>,
}

enum HostBinaryAction {
    None,
    AttachmentAck {
        client_id: ClientId,
        transfer_id: TransferId,
        next_chunk_index: u32,
        credit_chunks: u32,
    },
    AttachmentRejected {
        client_id: ClientId,
        transfer_id: TransferId,
        display_name: String,
        total_size: u64,
        reason: AttachmentAbortReason,
    },
    AttachmentReady(IncomingAttachment),
    FileFetchRequested {
        client_id: ClientId,
        transfer_id: TransferId,
        kind: FileFetchKindV1,
        text: String,
    },
    FileFetchAck {
        client_id: ClientId,
        transfer_id: TransferId,
        next_chunk_index: u32,
        credit_chunks: u32,
    },
    FileFetchResult {
        client_id: ClientId,
        transfer_id: TransferId,
        result: AttachmentResultV1,
    },
    TranscriptRequested {
        client_id: ClientId,
        request: TranscriptRequestV1,
    },
}

struct HostAttachmentCompletion {
    client_id: ClientId,
    transfer_id: TransferId,
    display_name: String,
    total_size: u64,
    result: AttachmentResultV1,
    detail: Option<String>,
}

#[derive(Debug)]
struct PreparedFileFetch {
    display_name: String,
    mime: Option<String>,
    data: Vec<u8>,
    sha256: [u8; 32],
    total_chunks: u32,
}

struct HostTranscriptCompletion {
    client_id: ClientId,
    response: TranscriptResponseV1,
}

struct HostFileFetchCompletion {
    client_id: ClientId,
    transfer_id: TransferId,
    requested_name: String,
    result: Result<PreparedFileFetch, HostFileFetchFailure>,
}

#[derive(Debug)]
struct HostFileFetchFailure {
    reason: AttachmentAbortReason,
    detail: String,
}

struct OutgoingFileFetch {
    transfer_id: TransferId,
    display_name: String,
    data: Vec<u8>,
    sha256: [u8; 32],
    total_chunks: u32,
    sent_chunks: u32,
    acknowledged_chunks: u32,
    finish_sent: bool,
}

impl OutgoingFileFetch {
    fn total_size(&self) -> u64 {
        u64::try_from(self.data.len()).unwrap_or(u64::MAX)
    }
}

#[derive(Default)]
struct HostAttachmentRuntime {
    incoming: HashMap<ClientId, IncomingAttachment>,
    processing: HashSet<(ClientId, TransferId)>,
    fetch_preparing: HashSet<(ClientId, TransferId)>,
    fetch_outgoing: HashMap<ClientId, OutgoingFileFetch>,
    /// Transcript reads running for viewers on this connection (ADR-0287).
    /// A read that finishes after its viewer left or the host reconnected
    /// is not answered.
    transcript_reads: HashSet<(ClientId, RequestId)>,
}

/// Where a share keeps its room so the same Agent session can take it back
/// after MuxDock restarts (ADR-0293). The share calls it from its async task,
/// so an implementation must not block.
pub trait HostRoomStore: Send + Sync {
    /// The room opened or was taken back, or its invite or viewers changed.
    fn save(&self, room: &SavedHostRoom);
    /// The host is connected to the room.
    fn touch(&self, sid: SessionId);
    /// The share left the room without closing it: the room now waits for
    /// its Agent session.
    fn release(&self, sid: SessionId);
    /// The room is gone for good: stopped, closed by the relay, or refused
    /// when taken back.
    fn forget(&self, sid: SessionId);
}

/// What a host needs to take its room back. `Debug` shows no secret.
#[derive(Clone)]
pub struct SavedHostRoom {
    pub sid: SessionId,
    /// The canonical invite: relay URL, room id, join token and room key.
    pub invite: Zeroizing<String>,
    pub resume_token: HostResumeToken,
    pub attachment_credit_chunks: u32,
    /// The first sequence of the run that saved the room. Its route and
    /// terminal sequences are above it.
    pub sequence_base: u64,
    /// Every viewer that joined the room, in this run and earlier ones.
    pub viewers: Vec<ClientId>,
}

impl fmt::Debug for SavedHostRoom {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SavedHostRoom")
            .field("sid", &self.sid)
            .field("invite", &"<redacted>")
            .field("resume_token", &self.resume_token)
            .field("attachment_credit_chunks", &self.attachment_credit_chunks)
            .field("sequence_base", &self.sequence_base)
            .field("viewers", &self.viewers.len())
            .finish()
    }
}

/// Viewers one saved room remembers. A room that admits more is not kept
/// across restarts: a viewer it forgot could have its frames replayed.
pub const SAVED_ROOM_MAX_VIEWERS: usize = 256;

/// Headroom above the previous run's base. One run sends far fewer frames,
/// so a clock that went backwards still can't bring a new run's sequences
/// down to an old run's.
const SEQUENCE_BASE_STEP: u64 = 1 << 32;

/// The first sequence of a run that takes a saved room back. The room key
/// is the same, so every route and terminal sequence must be above any an
/// earlier run sent: then neither the relay nor a viewer accepts an old
/// frame in place of a new one (ADR-0293). Microseconds since the epoch
/// grow faster than any run sends frames.
#[must_use]
pub fn next_sequence_base(previous: u64, now_micros: u64) -> u64 {
    now_micros.max(previous.saturating_add(SEQUENCE_BASE_STEP))
}

fn unix_micros() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| {
            u64::try_from(elapsed.as_micros()).unwrap_or(u64::MAX)
        })
}

struct HostRunContext {
    sid: SessionId,
    resume_token: HostResumeToken,
    room_key: RoomKey,
    config: HostShareConfig,
    label: Option<String>,
    tool: String,
    metadata: Arc<Mutex<SessionMetadataV1>>,
    terminal: Arc<TerminalRuntime>,
    terminal_sender: mpsc::Sender<HostTerminalOutbound>,
    generation: u64,
    writer: Arc<Mutex<Box<dyn Write + Send>>>,
    activity: Arc<SessionActivity>,
    attachment_target: HostAttachmentTarget,
    attachment_credit_chunks: u32,
    status: Arc<Mutex<HostShareStatus>>,
    transcript: Arc<Mutex<HostTranscriptState>>,
    rooms: Option<Arc<dyn HostRoomStore>>,
    /// Route and terminal sequences of this run start above it (ADR-0293).
    sequence_base: u64,
    /// Viewers of earlier runs. They rejoin under new ids, so a frame from
    /// one of them is a replay.
    retired_viewers: HashSet<ClientId>,
    /// Every viewer that joined, earlier runs included, for the saved room.
    viewers: Mutex<Vec<ClientId>>,
    /// The run ended without closing the room, so its saved copy stays.
    room_kept: AtomicBool,
    /// Cleared once the room can no longer be saved safely.
    room_saved: AtomicBool,
}

impl HostRunContext {
    /// End the run but leave the room suspended on the relay (ADR-0293).
    fn leave(&self, message: &str) -> String {
        self.room_kept.store(true, Ordering::Relaxed);
        message.to_owned()
    }

    fn save_room(&self) {
        let Some(rooms) = &self.rooms else {
            return;
        };
        if !self.room_saved.load(Ordering::Relaxed) {
            return;
        }
        let Some(invite) = self.status.lock().ok().and_then(|status| {
            status
                .invite
                .as_ref()
                .map(|invite| Zeroizing::new(invite.to_invite_string().expose_secret().to_owned()))
        }) else {
            return;
        };
        let viewers = self
            .viewers
            .lock()
            .map_or_else(|_| Vec::new(), |viewers| viewers.clone());
        rooms.save(&SavedHostRoom {
            sid: self.sid,
            invite,
            resume_token: self.resume_token.clone(),
            attachment_credit_chunks: self.attachment_credit_chunks,
            sequence_base: self.sequence_base,
            viewers,
        });
    }

    fn touch_room(&self) {
        if let Some(rooms) = &self.rooms
            && self.room_saved.load(Ordering::Relaxed)
        {
            rooms.touch(self.sid);
        }
    }

    /// Record a viewer that joined. `false` for a viewer of an earlier run,
    /// which only a relay replaying old traffic would announce.
    fn note_viewer(&self, client_id: ClientId) -> bool {
        if self.retired_viewers.contains(&client_id) {
            return false;
        }
        let count = {
            let Ok(mut viewers) = self.viewers.lock() else {
                return true;
            };
            if !viewers.contains(&client_id) {
                viewers.push(client_id);
            }
            viewers.len()
        };
        if count > SAVED_ROOM_MAX_VIEWERS {
            if self.room_saved.swap(false, Ordering::Relaxed)
                && let Some(rooms) = &self.rooms
            {
                rooms.forget(self.sid);
            }
        } else {
            self.save_room();
        }
        true
    }
}

struct RouteSequences {
    values: HashMap<SealedRoute, u64>,
    base: u64,
}

impl RouteSequences {
    fn new() -> Self {
        Self::after(0)
    }

    /// Sequences that start above `base` on every route (ADR-0293).
    fn after(base: u64) -> Self {
        Self {
            values: HashMap::new(),
            base,
        }
    }

    fn next(&mut self, route: SealedRoute) -> Result<u64, String> {
        let previous = self.values.get(&route).copied().unwrap_or(self.base);
        let next = previous
            .checked_add(1)
            .ok_or_else(|| "sealed route sequence is exhausted".to_owned())?;
        self.values.insert(route, next);
        Ok(next)
    }
}

/// Connect to the broker, open a room, and attach the ordered terminal
/// producer. The returned controller owns the room lifecycle. `rooms` keeps
/// the room so the same Agent session can take it back after a restart.
#[allow(clippy::too_many_arguments)]
pub async fn start_host_share(
    config: HostShareConfig,
    terminal: Arc<TerminalRuntime>,
    writer: Arc<Mutex<Box<dyn Write + Send>>>,
    activity: Arc<SessionActivity>,
    session_info: HostShareSessionInfo,
    attachment_target: HostAttachmentTarget,
    rooms: Option<Arc<dyn HostRoomStore>>,
) -> Result<HostShareController, String> {
    let HostShareSessionInfo {
        title,
        tool,
        metadata,
    } = session_info;
    let metadata = metadata_to_wire(metadata);
    metadata
        .validate()
        .map_err(|error| format!("Live Share session metadata is invalid: {error}"))?;
    let mut socket = time::timeout(CONNECT_TIMEOUT, connect_broker(config.broker.as_str()))
        .await
        .map_err(|_| "Live Share broker connection timed out".to_owned())?
        .map_err(|error| format!("Live Share broker is unreachable: {error}"))?
        .0;
    send_control(
        &mut socket,
        &ControlFrameV1::HostOpen {
            protocol_version: SHARE_PROTOCOL_VERSION,
            allow_input: true,
        },
    )
    .await?;
    let (sid, token, resume_token, attachment_credit_chunks) =
        receive_host_open(&mut socket).await?;
    if attachment_credit_chunks == 0 || attachment_credit_chunks > ATTACHMENT_CREDIT_MAX_CHUNKS {
        return Err("Live Share broker advertised an invalid attachment window".to_owned());
    }
    let room_key =
        RoomKey::generate().map_err(|_| "could not generate a room encryption key".to_owned())?;
    let label = bounded_label(&title);
    let invite = build_invite(&config, sid, token, &room_key, label.clone())?;

    let (terminal_sender, terminal_receiver) = mpsc::channel(HOST_TERMINAL_QUEUE_FRAMES);
    let generation = terminal.attach_host_share(terminal_sender.clone())?;
    let (command_sender, command_receiver) = mpsc::channel(HOST_COMMAND_QUEUE_FRAMES);
    let metadata = Arc::new(Mutex::new(metadata));
    let transcript = Arc::new(Mutex::new(HostTranscriptState::default()));
    let status = Arc::new(Mutex::new(HostShareStatus {
        invite: Some(invite),
        viewer_count: 0,
        active_viewer_count: 0,
        phase: HostSharePhase::Active,
        attachment: None,
        last_attachment_error: None,
        attachment_settled_at: None,
        file_fetch: None,
    }));
    let context = HostRunContext {
        sid,
        resume_token,
        room_key,
        config,
        label,
        tool,
        metadata: Arc::clone(&metadata),
        terminal: Arc::clone(&terminal),
        terminal_sender,
        generation,
        writer,
        activity,
        attachment_target,
        attachment_credit_chunks,
        status: Arc::clone(&status),
        transcript: Arc::clone(&transcript),
        rooms,
        sequence_base: 0,
        retired_viewers: HashSet::new(),
        viewers: Mutex::new(Vec::new()),
        room_kept: AtomicBool::new(false),
        room_saved: AtomicBool::new(true),
    };
    context.save_room();
    tokio::spawn(run_host_socket(
        Some(socket),
        terminal_receiver,
        command_receiver,
        context,
    ));

    Ok(HostShareController {
        inner: Arc::new(HostShareControllerInner {
            command: command_sender,
            sid,
            terminal,
            generation,
            status,
            metadata,
            transcript,
        }),
    })
}

/// Take back a room saved by an earlier run of MuxDock, for the same Agent
/// session (ADR-0293). Returns at once, and must run inside the Tokio
/// runtime: the controller shows the share as reconnecting until the relay
/// accepts the resume, and ends it, forgetting the room, if the relay no
/// longer has it.
#[allow(clippy::too_many_arguments)]
pub fn resume_host_share(
    policy: BrokerUrlPolicy,
    saved: SavedHostRoom,
    terminal: Arc<TerminalRuntime>,
    writer: Arc<Mutex<Box<dyn Write + Send>>>,
    activity: Arc<SessionActivity>,
    session_info: HostShareSessionInfo,
    attachment_target: HostAttachmentTarget,
    rooms: Arc<dyn HostRoomStore>,
) -> Result<HostShareController, String> {
    let invite = Invite::parse_with_policy(saved.invite.as_str(), policy)
        .map_err(|_| "the saved Live Share link is invalid".to_owned())?;
    if invite.session_id() != saved.sid {
        return Err("the saved Live Share link names another room".to_owned());
    }
    if saved.attachment_credit_chunks == 0
        || saved.attachment_credit_chunks > ATTACHMENT_CREDIT_MAX_CHUNKS
    {
        return Err("the saved Live Share room has an invalid attachment window".to_owned());
    }
    let HostShareSessionInfo {
        title: _,
        tool,
        metadata,
    } = session_info;
    let metadata = metadata_to_wire(metadata);
    metadata
        .validate()
        .map_err(|error| format!("Live Share session metadata is invalid: {error}"))?;
    let config = HostShareConfig {
        broker: invite.broker_request_url().clone(),
        policy,
    };
    let label = invite.label().map(str::to_owned);
    let room_key = invite.room_key().clone();
    let sequence_base = next_sequence_base(saved.sequence_base, unix_micros());

    let (terminal_sender, terminal_receiver) = mpsc::channel(HOST_TERMINAL_QUEUE_FRAMES);
    let generation = terminal
        .attach_host_share_after(terminal_sender.clone(), TerminalSeq::new(sequence_base))?;
    let (command_sender, command_receiver) = mpsc::channel(HOST_COMMAND_QUEUE_FRAMES);
    let metadata = Arc::new(Mutex::new(metadata));
    let transcript = Arc::new(Mutex::new(HostTranscriptState::default()));
    let status = Arc::new(Mutex::new(HostShareStatus {
        invite: Some(invite),
        viewer_count: 0,
        active_viewer_count: 0,
        phase: HostSharePhase::Reconnecting {
            attempt: 0,
            reason: "taking back the shared link".to_owned(),
        },
        attachment: None,
        last_attachment_error: None,
        attachment_settled_at: None,
        file_fetch: None,
    }));
    let retired_viewers = saved.viewers.iter().copied().collect();
    let context = HostRunContext {
        sid: saved.sid,
        resume_token: saved.resume_token,
        room_key,
        config,
        label,
        tool,
        metadata: Arc::clone(&metadata),
        terminal: Arc::clone(&terminal),
        terminal_sender,
        generation,
        writer,
        activity,
        attachment_target,
        attachment_credit_chunks: saved.attachment_credit_chunks,
        status: Arc::clone(&status),
        transcript: Arc::clone(&transcript),
        rooms: Some(rooms),
        sequence_base,
        retired_viewers,
        viewers: Mutex::new(saved.viewers),
        room_kept: AtomicBool::new(false),
        room_saved: AtomicBool::new(true),
    };
    tokio::spawn(run_host_socket(
        None,
        terminal_receiver,
        command_receiver,
        context,
    ));

    Ok(HostShareController {
        inner: Arc::new(HostShareControllerInner {
            command: command_sender,
            sid: saved.sid,
            terminal,
            generation,
            status,
            metadata,
            transcript,
        }),
    })
}

async fn receive_host_open(
    socket: &mut HostSocket,
) -> Result<(SessionId, JoinToken, HostResumeToken, u32), String> {
    time::timeout(CONNECT_TIMEOUT, async {
        loop {
            let message = socket
                .next()
                .await
                .ok_or_else(|| "Live Share broker closed during room creation".to_owned())?
                .map_err(|error| format!("Live Share broker read failed: {error}"))?;
            match message {
                Message::Text(text) => {
                    let frame = muxdock_share_proto::control::decode(text.as_bytes())
                        .map_err(|_| "Live Share broker sent invalid control data".to_owned())?;
                    return match frame {
                        ControlFrameV1::HostOpenOk {
                            sid,
                            token,
                            resume_token,
                            attachment_credit_chunks,
                        } => Ok((sid, token, resume_token, attachment_credit_chunks)),
                        ControlFrameV1::Error { code } => {
                            Err(format!("Live Share room creation failed: {code:?}"))
                        }
                        _ => Err("Live Share broker sent an unexpected room response".to_owned()),
                    };
                }
                Message::Ping(payload) => {
                    send_ws(socket, Message::Pong(payload)).await?;
                }
                Message::Close(_) => {
                    return Err("Live Share broker closed during room creation".to_owned());
                }
                Message::Binary(_) | Message::Pong(_) | Message::Frame(_) => {}
            }
        }
    })
    .await
    .map_err(|_| "Live Share room creation timed out".to_owned())?
}

fn build_invite(
    config: &HostShareConfig,
    sid: SessionId,
    token: JoinToken,
    room_key: &RoomKey,
    label: Option<String>,
) -> Result<Invite, String> {
    Invite::new(
        config.broker.clone(),
        sid,
        token,
        room_key.clone(),
        label,
        config.policy,
    )
    .map_err(|error| format!("could not build Live Share invite: {error}"))
}

fn bounded_label(label: &str) -> Option<String> {
    let label = label.trim();
    if label.is_empty() {
        return None;
    }
    let mut end = label.len().min(INVITE_LABEL_MAX_BYTES);
    while !label.is_char_boundary(end) {
        end -= 1;
    }
    Some(label[..end].to_owned())
}

/// Run one share until it ends. Without a `socket` the run starts by taking
/// a saved room back (ADR-0293).
#[allow(clippy::too_many_lines)]
async fn run_host_socket(
    socket: Option<HostSocket>,
    mut terminal_receiver: mpsc::Receiver<HostTerminalOutbound>,
    mut command_receiver: mpsc::Receiver<HostCommand>,
    context: HostRunContext,
) {
    let mut route_sequences = RouteSequences::after(context.sequence_base);
    let mut inbound_sequences = SequenceTracker::default();
    let mut attachments = HostAttachmentRuntime::default();
    let (attachment_completion_sender, mut attachment_completion_receiver) =
        mpsc::unbounded_channel();
    let (file_fetch_completion_sender, mut file_fetch_completion_receiver) =
        mpsc::unbounded_channel();
    // Not drained while reconnecting: a read that ends then is dropped by
    // `transcript_reads`, which the reconnect resets.
    let (transcript_completion_sender, mut transcript_completion_receiver) =
        mpsc::unbounded_channel::<HostTranscriptCompletion>();
    let mut pending_rotate = false;
    let mut pending_metadata = false;
    let mut output_encoder = OutputEncoderV1::new();
    let mut socket = if let Some(socket) = socket {
        socket
    } else {
        match reconnect_host_socket(
            &mut terminal_receiver,
            &context.terminal_sender,
            &mut command_receiver,
            &mut attachment_completion_receiver,
            &mut file_fetch_completion_receiver,
            &mut route_sequences,
            &mut output_encoder,
            &context,
            &mut pending_rotate,
            &mut pending_metadata,
            "taking back the shared link".to_owned(),
        )
        .await
        {
            Ok(resumed_socket) => {
                set_host_active(&context.status);
                // The new sequence base is saved before the next restart
                // needs it.
                context.save_room();
                context.terminal.flush_host_output(context.generation);
                resumed_socket
            }
            Err(final_message) => {
                finish_host_run(&context, &output_encoder, final_message);
                return;
            }
        }
    };
    let end_message = 'connections: loop {
        let mut heartbeat =
            time::interval_at(TokioInstant::now() + HEARTBEAT_INTERVAL, HEARTBEAT_INTERVAL);
        let mut last_inbound = TokioInstant::now();
        let mut relay_failure_check = time::interval(Duration::from_millis(250));
        let mut should_reconnect = true;
        // ADR-0258: one window after each output frame, send whatever output
        // the terminal held back meanwhile.
        let coalesce_window = context.terminal.host_output_coalesce_window();
        let coalesce_flush = time::sleep(Duration::ZERO);
        tokio::pin!(coalesce_flush);
        let mut coalesce_armed = false;
        let disconnect_message = loop {
            tokio::select! {
                biased;
                () = &mut coalesce_flush, if coalesce_armed => {
                    coalesce_armed = false;
                    context.terminal.flush_host_output(context.generation);
                }
                _ = relay_failure_check.tick() => {
                    let Some(failure) = context.terminal.host_share_failure(context.generation)
                    else {
                        continue;
                    };
                    if failure.recoverable {
                        break failure.reason;
                    }
                    should_reconnect = false;
                    let reason = format!("Live Share terminal relay failed: {}", failure.reason);
                    let _ = send_control(
                        &mut socket,
                        &ControlFrameV1::HostClose { sid: context.sid },
                    )
                    .await;
                    let _ = send_ws(&mut socket, Message::Close(None)).await;
                    break reason;
                }
                command = command_receiver.recv() => {
                    match command {
                        Some(HostCommand::RotateInvite) => {
                            if pending_rotate {
                                continue;
                            }
                            pending_rotate = true;
                            if let Err(error) = send_control(
                                &mut socket,
                                &ControlFrameV1::HostRotateInvite { sid: context.sid },
                            ).await {
                                break error;
                            }
                        }
                        Some(HostCommand::UpdateMetadata(metadata)) => {
                            if let Err(error) = send_session_info(
                                &mut socket,
                                &mut route_sequences,
                                &context,
                                *metadata,
                            ).await {
                                pending_metadata = true;
                                break error;
                            }
                        }
                        Some(HostCommand::Stop) => {
                            should_reconnect = false;
                            let _sent = send_control(
                                &mut socket,
                                &ControlFrameV1::HostClose { sid: context.sid },
                            ).await;
                            let _closed = send_ws(&mut socket, Message::Close(None)).await;
                            break "sharing stopped".to_owned();
                        }
                        Some(HostCommand::Leave) | None => {
                            // No `HostClose`: the relay suspends the room.
                            should_reconnect = false;
                            let _closed = send_ws(&mut socket, Message::Close(None)).await;
                            break context.leave(SHARING_LEFT);
                        }
                    }
                }
                incoming = socket.next() => {
                    last_inbound = TokioInstant::now();
                    match handle_incoming(
                        incoming,
                        &mut socket,
                        HostIncomingState {
                            route_sequences: &mut route_sequences,
                            inbound_sequences: &mut inbound_sequences,
                            attachments: &mut attachments,
                            pending_rotate: &mut pending_rotate,
                        },
                        HostCompletionSenders {
                            attachment: &attachment_completion_sender,
                            file_fetch: &file_fetch_completion_sender,
                            transcript: &transcript_completion_sender,
                        },
                        &context,
                    ).await {
                        Ok(HostIncoming::Continue) => {}
                        Ok(HostIncoming::End(message)) | Err(message) => break message,
                    }
                }
                outbound = terminal_receiver.recv() => {
                    let Some(outbound) = outbound else {
                        should_reconnect = false;
                        break context.leave("host relay queue is unavailable; sharing stopped");
                    };
                    let is_output = matches!(outbound, HostTerminalOutbound::Output { .. });
                    if let Err(error) = send_terminal_outbound(
                        &mut socket,
                        &context,
                        &mut route_sequences,
                        &mut output_encoder,
                        outbound,
                    ).await {
                        break error;
                    }
                    if is_output && !coalesce_window.is_zero() {
                        coalesce_flush
                            .as_mut()
                            .reset(TokioInstant::now() + coalesce_window);
                        coalesce_armed = true;
                    }
                }
                completion = attachment_completion_receiver.recv() => {
                    let Some(completion) = completion else {
                        continue;
                    };
                    if !attachments
                        .processing
                        .remove(&(completion.client_id, completion.transfer_id))
                    {
                        continue;
                    }
                    if let Err(error) = send_attachment_result(
                        &mut socket,
                        &mut route_sequences,
                        &context,
                        completion.client_id,
                        completion.transfer_id,
                        completion.result.clone(),
                    ).await {
                        break error;
                    }
                    let phase = match completion.result {
                        AttachmentResultV1::Accepted { .. } => {
                            LiveShareAttachmentPhase::Completed
                        }
                        AttachmentResultV1::Rejected { reason } => {
                            LiveShareAttachmentPhase::Failed(
                                completion
                                    .detail
                                    .unwrap_or_else(|| attachment_abort_message(reason)),
                            )
                        }
                    };
                    set_host_attachment(
                        &context.status,
                        Some(LiveShareAttachmentDisplay {
                            name: completion.display_name,
                            phase,
                            completed_bytes: completion.total_size,
                            total_bytes: completion.total_size,
                        }),
                    );
                }
                Some(completion) = transcript_completion_receiver.recv() => {
                    let key = (completion.client_id, completion.response.request_id);
                    if !attachments.transcript_reads.remove(&key) {
                        continue;
                    }
                    if let Err(error) = send_transcript_response(
                        &mut socket,
                        &mut route_sequences,
                        &context,
                        completion.client_id,
                        completion.response,
                    ).await {
                        break error;
                    }
                }
                completion = file_fetch_completion_receiver.recv() => {
                    let Some(completion) = completion else {
                        continue;
                    };
                    let key = (completion.client_id, completion.transfer_id);
                    if !attachments.fetch_preparing.remove(&key) {
                        continue;
                    }
                    match completion.result {
                        Ok(prepared) => {
                            let declared_size = u64::try_from(prepared.data.len())
                                .unwrap_or(u64::MAX);
                            let response = FileFetchResponseV1::Offered {
                                declared_size,
                                display_name: prepared.display_name.clone(),
                                mime: prepared.mime,
                            };
                            let outgoing = OutgoingFileFetch {
                                transfer_id: completion.transfer_id,
                                display_name: prepared.display_name.clone(),
                                data: prepared.data,
                                sha256: prepared.sha256,
                                total_chunks: prepared.total_chunks,
                                sent_chunks: 0,
                                acknowledged_chunks: 0,
                                finish_sent: false,
                            };
                            attachments.fetch_outgoing.insert(completion.client_id, outgoing);
                            if let Err(error) = send_file_fetch_response(
                                &mut socket,
                                &mut route_sequences,
                                &context,
                                completion.client_id,
                                completion.transfer_id,
                                response,
                            ).await {
                                break error;
                            }
                            set_host_file_fetch(
                                &context.status,
                                Some(LiveShareFileFetchDisplay {
                                    name: prepared.display_name,
                                    phase: LiveShareFileFetchPhase::WaitingForReceiver,
                                    completed_bytes: 0,
                                    total_bytes: declared_size,
                                }),
                            );
                        }
                        Err(failure) => {
                            if let Err(error) = send_file_fetch_response(
                                &mut socket,
                                &mut route_sequences,
                                &context,
                                completion.client_id,
                                completion.transfer_id,
                                FileFetchResponseV1::Rejected {
                                    reason: failure.reason,
                                },
                            ).await {
                                break error;
                            }
                            set_host_file_fetch(
                                &context.status,
                                Some(LiveShareFileFetchDisplay {
                                    name: completion.requested_name,
                                    phase: LiveShareFileFetchPhase::Failed(failure.detail),
                                    completed_bytes: 0,
                                    total_bytes: 0,
                                }),
                            );
                        }
                    }
                }
                _ = heartbeat.tick() => {
                    if relay_went_silent(last_inbound, TokioInstant::now()) {
                        break RELAY_SILENT.to_owned();
                    }
                    if let Err(error) = send_control(&mut socket, &ControlFrameV1::Ping).await {
                        break error;
                    }
                    context.touch_room();
                }
            }
        };

        if !should_reconnect {
            break 'connections disconnect_message;
        }

        attachments = HostAttachmentRuntime::default();
        match reconnect_host_socket(
            &mut terminal_receiver,
            &context.terminal_sender,
            &mut command_receiver,
            &mut attachment_completion_receiver,
            &mut file_fetch_completion_receiver,
            &mut route_sequences,
            &mut output_encoder,
            &context,
            &mut pending_rotate,
            &mut pending_metadata,
            disconnect_message,
        )
        .await
        {
            Ok(resumed_socket) => {
                socket = resumed_socket;
                set_host_active(&context.status);
                // Output held back while reconnecting leaves now.
                context.terminal.flush_host_output(context.generation);
            }
            Err(final_message) => break 'connections final_message,
        }
    };

    finish_host_run(&context, &output_encoder, end_message);
}

/// Why a share left its room without closing it (ADR-0293).
const SHARING_LEFT: &str = "sharing left; the link waits for this session";

fn finish_host_run(context: &HostRunContext, encoder: &OutputEncoderV1, message: String) {
    log_output_compression(encoder, "share ended");
    context.terminal.detach_host_share(context.generation);
    if let Some(rooms) = &context.rooms {
        if context.room_kept.load(Ordering::Relaxed) {
            if context.room_saved.load(Ordering::Relaxed) {
                rooms.release(context.sid);
            }
        } else {
            rooms.forget(context.sid);
        }
    }
    set_ended(&context.status, message);
}

/// ADR-0257: per-room output totals under `MUXDOCK_DEBUG`, so the ratio can be
/// checked on real sessions.
fn log_output_compression(encoder: &OutputEncoderV1, when: &str) {
    if !crate::debug_enabled() || encoder.frames() == 0 {
        return;
    }
    let decoded = encoder.decoded_bytes();
    let compressed = encoder.encoded_bytes();
    let percent = compressed
        .saturating_mul(100)
        .checked_div(decoded)
        .unwrap_or(0);
    eprintln!(
        "[muxdock] live share output ({when}): {} frames, {decoded} bytes -> {compressed} compressed ({percent}%)",
        encoder.frames()
    );
}

enum HostResumeFailure {
    Retry(String),
    End(String),
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
async fn reconnect_host_socket(
    terminal_receiver: &mut mpsc::Receiver<HostTerminalOutbound>,
    terminal_sender: &mpsc::Sender<HostTerminalOutbound>,
    command_receiver: &mut mpsc::Receiver<HostCommand>,
    attachment_completion_receiver: &mut mpsc::UnboundedReceiver<HostAttachmentCompletion>,
    file_fetch_completion_receiver: &mut mpsc::UnboundedReceiver<HostFileFetchCompletion>,
    route_sequences: &mut RouteSequences,
    output_encoder: &mut OutputEncoderV1,
    context: &HostRunContext,
    pending_rotate: &mut bool,
    pending_metadata: &mut bool,
    initial_reason: String,
) -> Result<HostSocket, String> {
    let mut attempt = 0_u32;
    let mut retry_delay = Duration::ZERO;
    let mut reason = initial_reason;
    loop {
        attempt = attempt.saturating_add(1);
        set_host_reconnecting(&context.status, attempt, reason.clone());

        if !retry_delay.is_zero() {
            let wait = time::sleep(retry_delay);
            tokio::pin!(wait);
            loop {
                tokio::select! {
                    biased;
                    command = command_receiver.recv() => {
                        stage_host_reconnect_command(
                            command.as_ref(),
                            pending_rotate,
                            pending_metadata,
                            context,
                        )?;
                    }
                    outbound = terminal_receiver.recv() => {
                        if outbound.is_none() {
                            return Err(context.leave(
                                "host relay queue is unavailable; sharing stopped",
                            ));
                        }
                    }
                    completion = attachment_completion_receiver.recv() => {
                        drop(completion);
                    }
                    completion = file_fetch_completion_receiver.recv() => {
                        drop(completion);
                    }
                    () = &mut wait => break,
                }
            }
        }

        let connect = time::timeout(
            CONNECT_TIMEOUT,
            connect_broker(context.config.broker.as_str()),
        );
        tokio::pin!(connect);
        let connected = loop {
            tokio::select! {
                biased;
                command = command_receiver.recv() => {
                    stage_host_reconnect_command(command.as_ref(), pending_rotate, pending_metadata, context)?;
                }
                result = &mut connect => break result,
                outbound = terminal_receiver.recv() => {
                    if outbound.is_none() {
                        return Err(context.leave(
                            "host relay queue is unavailable; sharing stopped",
                        ));
                    }
                }
                completion = attachment_completion_receiver.recv() => {
                    drop(completion);
                }
                completion = file_fetch_completion_receiver.recv() => {
                    drop(completion);
                }
            }
        };
        let mut candidate = match connected {
            Ok(Ok((socket, _response))) => socket,
            Ok(Err(error)) => {
                reason = format!("Live Share broker is unreachable: {error}");
                retry_delay = next_reconnect_delay(retry_delay);
                continue;
            }
            Err(_) => {
                "Live Share broker connection timed out".clone_into(&mut reason);
                retry_delay = next_reconnect_delay(retry_delay);
                continue;
            }
        };

        let base_terminal_seq = context
            .terminal
            .host_share_terminal_seq(context.generation)?;
        let mut buffered_terminal = VecDeque::new();
        let handshake_result = {
            let handshake = async {
                send_control(
                    &mut candidate,
                    &ControlFrameV1::HostResume {
                        protocol_version: SHARE_PROTOCOL_VERSION,
                        sid: context.sid,
                        resume_token: context.resume_token.clone(),
                        last_terminal_seq: base_terminal_seq,
                    },
                )
                .await
                .map_err(HostResumeFailure::Retry)?;
                receive_host_resume(&mut candidate, context.sid).await
            };
            tokio::pin!(handshake);
            loop {
                tokio::select! {
                    biased;
                    command = command_receiver.recv() => {
                        stage_host_reconnect_command(
                            command.as_ref(),
                            pending_rotate,
                            pending_metadata,
                            context,
                        )?;
                    }
                    result = &mut handshake => break Some(result),
                    outbound = terminal_receiver.recv() => {
                        let Some(outbound) = outbound else {
                            return Err(context.leave(
                                "host relay queue is unavailable; sharing stopped",
                            ));
                        };
                        if outbound
                            .terminal_seq()
                            .is_some_and(|terminal_seq| terminal_seq > base_terminal_seq)
                        {
                            if buffered_terminal.len() >= HOST_TERMINAL_QUEUE_FRAMES {
                                break None;
                            }
                            buffered_terminal.push_back(outbound);
                        }
                    }
                    completion = attachment_completion_receiver.recv() => {
                        drop(completion);
                    }
                    completion = file_fetch_completion_receiver.recv() => {
                        drop(completion);
                    }
                }
            }
        };
        let Some(handshake_result) = handshake_result else {
            "Live Share output stayed busy while the host was reconnecting".clone_into(&mut reason);
            retry_delay = next_reconnect_delay(retry_delay);
            continue;
        };
        match handshake_result {
            Ok(attachment_credit_chunks)
                if attachment_credit_chunks == context.attachment_credit_chunks => {}
            Ok(_) => {
                return Err(
                    "Live Share broker changed the attachment window while resuming".to_owned(),
                );
            }
            Err(HostResumeFailure::Retry(message)) => {
                reason = message;
                retry_delay = next_reconnect_delay(retry_delay);
                continue;
            }
            Err(HostResumeFailure::End(message)) => return Err(message),
        }

        context
            .terminal
            .reattach_host_share(context.generation, terminal_sender.clone())?;

        // Output queued before the outage was dropped, so the stream restarts
        // on the new socket (ADR-0257).
        output_encoder.restart();
        let mut delivery_failed = None;
        while let Some(outbound) = buffered_terminal.pop_front() {
            if let Err(error) = send_terminal_outbound(
                &mut candidate,
                context,
                route_sequences,
                output_encoder,
                outbound,
            )
            .await
            {
                delivery_failed = Some(error);
                break;
            }
        }
        if let Some(error) = delivery_failed {
            reason = error;
            retry_delay = next_reconnect_delay(retry_delay);
            continue;
        }

        if *pending_rotate
            && let Err(error) = send_control(
                &mut candidate,
                &ControlFrameV1::HostRotateInvite { sid: context.sid },
            )
            .await
        {
            reason = error;
            retry_delay = next_reconnect_delay(retry_delay);
            continue;
        }
        if *pending_metadata {
            let metadata = context
                .metadata
                .lock()
                .map_err(|_| "sharing metadata state is unavailable".to_owned())?
                .clone();
            if let Err(error) =
                send_session_info(&mut candidate, route_sequences, context, metadata).await
            {
                reason = error;
                retry_delay = next_reconnect_delay(retry_delay);
                continue;
            }
            *pending_metadata = false;
        }
        return Ok(candidate);
    }
}

fn stage_host_reconnect_command(
    command: Option<&HostCommand>,
    pending_rotate: &mut bool,
    pending_metadata: &mut bool,
    context: &HostRunContext,
) -> Result<(), String> {
    match command {
        Some(HostCommand::RotateInvite) => *pending_rotate = true,
        Some(HostCommand::UpdateMetadata(_)) => *pending_metadata = true,
        Some(HostCommand::Stop) => return Err("sharing stopped".to_owned()),
        Some(HostCommand::Leave) | None => return Err(context.leave(SHARING_LEFT)),
    }
    Ok(())
}

fn next_reconnect_delay(current: Duration) -> Duration {
    if current.is_zero() {
        RECONNECT_BASE_DELAY
    } else {
        std::cmp::min(RECONNECT_MAX_DELAY, current.saturating_mul(2))
    }
}

async fn receive_host_resume(
    socket: &mut HostSocket,
    expected_sid: SessionId,
) -> Result<u32, HostResumeFailure> {
    time::timeout(CONNECT_TIMEOUT, async {
        loop {
            let message = socket
                .next()
                .await
                .ok_or_else(|| {
                    HostResumeFailure::Retry(
                        "Live Share broker closed during host reconnect".to_owned(),
                    )
                })?
                .map_err(|error| {
                    HostResumeFailure::Retry(format!(
                        "Live Share broker read failed while reconnecting: {error}"
                    ))
                })?;
            match message {
                Message::Text(text) => {
                    let frame =
                        muxdock_share_proto::control::decode(text.as_bytes()).map_err(|_| {
                            HostResumeFailure::End(
                                "Live Share broker sent invalid reconnect data".to_owned(),
                            )
                        })?;
                    return match frame {
                        ControlFrameV1::HostResumeOk {
                            sid,
                            attachment_credit_chunks,
                        } if sid == expected_sid => Ok(attachment_credit_chunks),
                        ControlFrameV1::Error { code } => Err(host_resume_protocol_failure(code)),
                        _ => Err(HostResumeFailure::End(
                            "Live Share broker sent an unexpected reconnect response".to_owned(),
                        )),
                    };
                }
                Message::Ping(payload) => send_ws(socket, Message::Pong(payload))
                    .await
                    .map_err(HostResumeFailure::Retry)?,
                Message::Close(_) => {
                    return Err(HostResumeFailure::Retry(
                        "Live Share broker closed during host reconnect".to_owned(),
                    ));
                }
                Message::Binary(_) | Message::Pong(_) | Message::Frame(_) => {}
            }
        }
    })
    .await
    .map_err(|_| HostResumeFailure::Retry("Live Share host reconnect timed out".to_owned()))?
}

fn host_resume_protocol_failure(code: ProtocolErrorCode) -> HostResumeFailure {
    let message = protocol_error_message(code);
    if matches!(
        code,
        ProtocolErrorCode::UnknownRoom
            | ProtocolErrorCode::RoomClosed
            | ProtocolErrorCode::AuthenticationFailed
            | ProtocolErrorCode::ProtocolMismatch
            | ProtocolErrorCode::InvalidSequence
    ) {
        HostResumeFailure::End(message)
    } else {
        HostResumeFailure::Retry(message)
    }
}

enum HostIncoming {
    Continue,
    End(String),
}

struct HostCompletionSenders<'a> {
    attachment: &'a mpsc::UnboundedSender<HostAttachmentCompletion>,
    file_fetch: &'a mpsc::UnboundedSender<HostFileFetchCompletion>,
    transcript: &'a mpsc::UnboundedSender<HostTranscriptCompletion>,
}

struct HostIncomingState<'a> {
    route_sequences: &'a mut RouteSequences,
    inbound_sequences: &'a mut SequenceTracker,
    attachments: &'a mut HostAttachmentRuntime,
    pending_rotate: &'a mut bool,
}

async fn handle_incoming(
    incoming: Option<Result<Message, tungstenite::Error>>,
    socket: &mut HostSocket,
    state: HostIncomingState<'_>,
    completion_senders: HostCompletionSenders<'_>,
    context: &HostRunContext,
) -> Result<HostIncoming, String> {
    let HostIncomingState {
        route_sequences,
        inbound_sequences,
        attachments,
        pending_rotate,
    } = state;
    let Some(message) = incoming else {
        return Ok(HostIncoming::End(
            "Live Share broker disconnected".to_owned(),
        ));
    };
    let message = message.map_err(|error| format!("Live Share broker read failed: {error}"))?;
    match message {
        Message::Text(text) => {
            let frame = muxdock_share_proto::control::decode(text.as_bytes())
                .map_err(|_| "Live Share broker sent invalid control data".to_owned())?;
            handle_control(
                frame,
                socket,
                route_sequences,
                attachments,
                pending_rotate,
                context,
            )
            .await
        }
        Message::Binary(frame) => {
            match handle_binary(
                &frame,
                inbound_sequences,
                &mut attachments.incoming,
                context,
            )? {
                HostBinaryAction::None => {}
                HostBinaryAction::AttachmentAck {
                    client_id,
                    transfer_id,
                    next_chunk_index,
                    credit_chunks,
                } => {
                    send_attachment_ack(
                        socket,
                        route_sequences,
                        context,
                        client_id,
                        transfer_id,
                        next_chunk_index,
                        credit_chunks,
                    )
                    .await?;
                }
                HostBinaryAction::AttachmentRejected {
                    client_id,
                    transfer_id,
                    display_name,
                    total_size,
                    reason,
                } => {
                    send_attachment_result(
                        socket,
                        route_sequences,
                        context,
                        client_id,
                        transfer_id,
                        AttachmentResultV1::Rejected { reason },
                    )
                    .await?;
                    set_host_attachment(
                        &context.status,
                        Some(LiveShareAttachmentDisplay {
                            name: display_name,
                            phase: LiveShareAttachmentPhase::Failed(attachment_abort_message(
                                reason,
                            )),
                            completed_bytes: total_size,
                            total_bytes: total_size,
                        }),
                    );
                }
                HostBinaryAction::AttachmentReady(attachment) => {
                    let key = (attachment.client_id, attachment.transfer_id);
                    attachments.processing.insert(key);
                    set_host_attachment(
                        &context.status,
                        Some(LiveShareAttachmentDisplay {
                            name: attachment.display_name.clone(),
                            phase: LiveShareAttachmentPhase::Processing,
                            completed_bytes: attachment.declared_size,
                            total_bytes: attachment.declared_size,
                        }),
                    );
                    spawn_attachment_ingest(
                        attachment,
                        context,
                        completion_senders.attachment.clone(),
                    );
                }
                HostBinaryAction::FileFetchRequested {
                    client_id,
                    transfer_id,
                    kind,
                    text,
                } => {
                    if attachments.incoming.contains_key(&client_id)
                        || attachments
                            .processing
                            .iter()
                            .any(|(candidate, _)| *candidate == client_id)
                        || attachments
                            .fetch_preparing
                            .iter()
                            .any(|(candidate, _)| *candidate == client_id)
                        || attachments.fetch_outgoing.contains_key(&client_id)
                    {
                        return Err(
                            "Live Share joiner started overlapping file transfers".to_owned()
                        );
                    }
                    attachments.fetch_preparing.insert((client_id, transfer_id));
                    set_host_file_fetch(
                        &context.status,
                        Some(LiveShareFileFetchDisplay {
                            name: text.clone(),
                            phase: LiveShareFileFetchPhase::Preparing,
                            completed_bytes: 0,
                            total_bytes: 0,
                        }),
                    );
                    spawn_host_file_fetch_prepare(
                        client_id,
                        transfer_id,
                        kind,
                        text,
                        context,
                        completion_senders.file_fetch.clone(),
                    );
                }
                HostBinaryAction::FileFetchAck {
                    client_id,
                    transfer_id,
                    next_chunk_index,
                    credit_chunks,
                } => {
                    send_host_file_fetch_window(
                        socket,
                        route_sequences,
                        attachments,
                        context,
                        client_id,
                        transfer_id,
                        next_chunk_index,
                        credit_chunks,
                    )
                    .await?;
                }
                HostBinaryAction::FileFetchResult {
                    client_id,
                    transfer_id,
                    result,
                } => {
                    finish_host_file_fetch(
                        &mut attachments.fetch_outgoing,
                        client_id,
                        transfer_id,
                        &result,
                        context,
                    )?;
                }
                HostBinaryAction::TranscriptRequested { client_id, request } => {
                    start_host_transcript_read(
                        socket,
                        route_sequences,
                        &mut attachments.transcript_reads,
                        completion_senders.transcript,
                        context,
                        client_id,
                        request,
                    )
                    .await?;
                }
            }
            Ok(HostIncoming::Continue)
        }
        Message::Ping(payload) => {
            send_ws(socket, Message::Pong(payload)).await?;
            Ok(HostIncoming::Continue)
        }
        Message::Pong(_) | Message::Frame(_) => Ok(HostIncoming::Continue),
        Message::Close(_) => Ok(HostIncoming::End(
            "Live Share broker closed the connection".to_owned(),
        )),
    }
}

async fn handle_control(
    frame: ControlFrameV1,
    socket: &mut HostSocket,
    route_sequences: &mut RouteSequences,
    attachments: &mut HostAttachmentRuntime,
    pending_rotate: &mut bool,
    context: &HostRunContext,
) -> Result<HostIncoming, String> {
    match frame {
        ControlFrameV1::ViewerJoined { sid, client_id } if sid == context.sid => {
            if !context.note_viewer(client_id) {
                // A viewer from before a restart rejoins under a new id, so
                // only a replay names an old one (ADR-0293).
                return Ok(HostIncoming::Continue);
            }
            let metadata = context
                .metadata
                .lock()
                .map_err(|_| "sharing metadata state is unavailable".to_owned())?
                .clone();
            send_session_info(socket, route_sequences, context, metadata).await?;
            spawn_snapshot_job(Arc::clone(&context.terminal), context.generation, client_id);
            Ok(HostIncoming::Continue)
        }
        ControlFrameV1::ViewerLeft { sid, client_id } if sid == context.sid => {
            attachments.incoming.remove(&client_id);
            attachments
                .processing
                .retain(|(candidate, _)| *candidate != client_id);
            attachments
                .fetch_preparing
                .retain(|(candidate, _)| *candidate != client_id);
            attachments.fetch_outgoing.remove(&client_id);
            attachments
                .transcript_reads
                .retain(|(candidate, _)| *candidate != client_id);
            Ok(HostIncoming::Continue)
        }
        ControlFrameV1::PresenceChanged { sid, clients } if sid == context.sid => {
            update_presence(&context.status, &clients);
            Ok(HostIncoming::Continue)
        }
        ControlFrameV1::HostRotateInviteOk { sid, token } if sid == context.sid => {
            let invite = build_invite(
                &context.config,
                context.sid,
                token,
                &context.room_key,
                context.label.clone(),
            )?;
            replace_invite(&context.status, invite);
            *pending_rotate = false;
            context.save_room();
            Ok(HostIncoming::Continue)
        }
        ControlFrameV1::Closed { sid, reason } if sid == context.sid => {
            Ok(HostIncoming::End(room_closed_message(reason)))
        }
        ControlFrameV1::Error { code } if is_attachment_protocol_error(code) => {
            let previous = context
                .status
                .lock()
                .ok()
                .and_then(|status| status.attachment.clone());
            let (name, completed_bytes, total_bytes) = previous.map_or_else(
                || ("attachment".to_owned(), 0, 0),
                |attachment| {
                    (
                        attachment.name,
                        attachment.completed_bytes,
                        attachment.total_bytes,
                    )
                },
            );
            set_host_attachment(
                &context.status,
                Some(LiveShareAttachmentDisplay {
                    name,
                    phase: LiveShareAttachmentPhase::Failed(protocol_error_message(code)),
                    completed_bytes,
                    total_bytes,
                }),
            );
            Ok(HostIncoming::Continue)
        }
        ControlFrameV1::Error { code } => Ok(HostIncoming::End(protocol_error_message(code))),
        ControlFrameV1::Ping => {
            send_control(socket, &ControlFrameV1::Pong).await?;
            Ok(HostIncoming::Continue)
        }
        ControlFrameV1::AttachmentAborted {
            sid,
            client_id,
            transfer_id,
            reason,
        } if sid == context.sid => {
            let should_remove = attachments
                .incoming
                .get(&client_id)
                .is_some_and(|attachment| attachment.transfer_id == transfer_id);
            let removed = if should_remove {
                attachments.incoming.remove(&client_id)
            } else {
                None
            };
            let was_processing = attachments.processing.remove(&(client_id, transfer_id));
            let was_preparing = attachments
                .fetch_preparing
                .remove(&(client_id, transfer_id));
            let removed_fetch = attachments
                .fetch_outgoing
                .get(&client_id)
                .is_some_and(|fetch| fetch.transfer_id == transfer_id)
                .then(|| attachments.fetch_outgoing.remove(&client_id))
                .flatten();
            if removed.is_some() || was_processing {
                let (name, completed_bytes, total_bytes) = removed.map_or_else(
                    || ("attachment".to_owned(), 0, 0),
                    |attachment| {
                        (
                            attachment.display_name,
                            u64::try_from(attachment.bytes.len()).unwrap_or(u64::MAX),
                            attachment.declared_size,
                        )
                    },
                );
                set_host_attachment(
                    &context.status,
                    Some(LiveShareAttachmentDisplay {
                        name,
                        phase: LiveShareAttachmentPhase::Failed(attachment_abort_message(reason)),
                        completed_bytes,
                        total_bytes,
                    }),
                );
            }
            if was_preparing || removed_fetch.is_some() {
                let (name, completed_bytes, total_bytes) = removed_fetch.map_or_else(
                    || ("file".to_owned(), 0, 0),
                    |fetch| {
                        let total_size = fetch.total_size();
                        (
                            fetch.display_name,
                            attachment_bytes_through(fetch.sent_chunks, total_size),
                            total_size,
                        )
                    },
                );
                set_host_file_fetch(
                    &context.status,
                    Some(LiveShareFileFetchDisplay {
                        name,
                        phase: LiveShareFileFetchPhase::Failed(attachment_abort_message(reason)),
                        completed_bytes,
                        total_bytes,
                    }),
                );
            }
            Ok(HostIncoming::Continue)
        }
        ControlFrameV1::Pong => Ok(HostIncoming::Continue),
        ControlFrameV1::BridgeOpen { .. }
        | ControlFrameV1::BridgeJoin { .. }
        | ControlFrameV1::HostOpen { .. }
        | ControlFrameV1::HostOpenOk { .. }
        | ControlFrameV1::HostResume { .. }
        | ControlFrameV1::HostResumeOk { .. }
        | ControlFrameV1::HostRotateInvite { .. }
        | ControlFrameV1::Join { .. }
        | ControlFrameV1::Probe { .. }
        | ControlFrameV1::ProbeOk { .. }
        | ControlFrameV1::JoinOk { .. }
        | ControlFrameV1::ViewerJoined { .. }
        | ControlFrameV1::ViewerLeft { .. }
        | ControlFrameV1::PresenceChanged { .. }
        | ControlFrameV1::HostRotateInviteOk { .. }
        | ControlFrameV1::HostClose { .. }
        | ControlFrameV1::Closed { .. }
        | ControlFrameV1::AttachmentAborted { .. } => {
            Err("Live Share broker sent control data for a different room or role".to_owned())
        }
    }
}

fn handle_binary(
    frame: &[u8],
    inbound_sequences: &mut SequenceTracker,
    attachments: &mut HashMap<ClientId, IncomingAttachment>,
    context: &HostRunContext,
) -> Result<HostBinaryAction, String> {
    let envelope = sealed::decode(frame)
        .map_err(|_| "Live Share broker sent an invalid encrypted frame".to_owned())?;
    let SenderId::Joiner(client_id) = envelope.sender else {
        return Err("Live Share broker sent host-originated data back to the host".to_owned());
    };
    if context.retired_viewers.contains(&client_id) {
        return Err("Live Share broker relayed a frame from before the restart".to_owned());
    }
    let payload = sealed::open(
        &context.room_key,
        context.sid,
        Recipient::Host,
        inbound_sequences,
        &envelope,
    )
    .map_err(|_| "Live Share encrypted frame authentication failed".to_owned())?;
    match payload {
        SealedPayloadV1::ViewerInput { bytes } => {
            context.terminal.note_remote_input();
            context
                .activity
                .write_viewer_input(&context.terminal.screen(), &context.writer, &bytes)
                .map_err(|error| format!("host PTY input failed: {error}"))?;
            Ok(HostBinaryAction::None)
        }
        SealedPayloadV1::TerminalSnapshotAck { .. } => Ok(HostBinaryAction::None),
        SealedPayloadV1::FileFetchRequest {
            transfer_id,
            kind,
            text,
        } => Ok(HostBinaryAction::FileFetchRequested {
            client_id,
            transfer_id,
            kind,
            text,
        }),
        SealedPayloadV1::AttachmentAck {
            transfer_id,
            next_chunk_index,
            credit_chunks,
        } => Ok(HostBinaryAction::FileFetchAck {
            client_id,
            transfer_id,
            next_chunk_index,
            credit_chunks,
        }),
        SealedPayloadV1::AttachmentResult {
            transfer_id,
            result,
        } => Ok(HostBinaryAction::FileFetchResult {
            client_id,
            transfer_id,
            result,
        }),
        SealedPayloadV1::TranscriptRequest { request } => {
            Ok(HostBinaryAction::TranscriptRequested { client_id, request })
        }
        SealedPayloadV1::AttachmentOffer {
            transfer_id,
            declared_size,
            display_name,
            ..
        } => {
            if attachments.contains_key(&client_id) {
                return Err("Live Share joiner offered overlapping attachments".to_owned());
            }
            let total_chunks = attachment_total_chunks(
                usize::try_from(declared_size)
                    .map_err(|_| "attachment size cannot fit in memory".to_owned())?,
            )?;
            let credit_chunks = context.attachment_credit_chunks.min(total_chunks);
            let display_name = sanitize_attachment_name(&display_name);
            let capacity = usize::try_from(declared_size)
                .map_err(|_| "attachment size cannot fit in memory".to_owned())?;
            attachments.insert(
                client_id,
                IncomingAttachment {
                    client_id,
                    transfer_id,
                    display_name: display_name.clone(),
                    declared_size,
                    total_chunks,
                    next_chunk_index: 0,
                    bytes: Vec::with_capacity(capacity),
                    invalid_reason: None,
                },
            );
            set_host_attachment(
                &context.status,
                Some(LiveShareAttachmentDisplay {
                    name: display_name,
                    phase: LiveShareAttachmentPhase::Sending,
                    completed_bytes: 0,
                    total_bytes: declared_size,
                }),
            );
            Ok(HostBinaryAction::AttachmentAck {
                client_id,
                transfer_id,
                next_chunk_index: 0,
                credit_chunks,
            })
        }
        SealedPayloadV1::AttachmentChunk {
            transfer_id,
            chunk_index,
            bytes,
        } => {
            let attachment = attachments
                .get_mut(&client_id)
                .ok_or_else(|| "Live Share joiner sent a chunk without an offer".to_owned())?;
            if attachment.transfer_id != transfer_id {
                return Err("Live Share joiner changed attachment transfer ID".to_owned());
            }
            let remaining = usize::try_from(
                attachment
                    .declared_size
                    .saturating_sub(u64::try_from(attachment.bytes.len()).unwrap_or(u64::MAX)),
            )
            .unwrap_or(0);
            let expected_len = remaining.min(BULK_CHUNK_MAX_BYTES);
            if chunk_index != attachment.next_chunk_index || bytes.len() != expected_len {
                attachment
                    .invalid_reason
                    .get_or_insert(AttachmentAbortReason::InvalidChunk);
            }
            attachment.bytes.extend_from_slice(&bytes);
            attachment.next_chunk_index = attachment
                .next_chunk_index
                .checked_add(1)
                .ok_or_else(|| "attachment chunk sequence is exhausted".to_owned())?;
            let next_chunk_index = attachment.next_chunk_index;
            let credit_chunks = context
                .attachment_credit_chunks
                .min(attachment.total_chunks.saturating_sub(next_chunk_index));
            set_host_attachment(
                &context.status,
                Some(LiveShareAttachmentDisplay {
                    name: attachment.display_name.clone(),
                    phase: LiveShareAttachmentPhase::Sending,
                    completed_bytes: u64::try_from(attachment.bytes.len()).unwrap_or(u64::MAX),
                    total_bytes: attachment.declared_size,
                }),
            );
            Ok(HostBinaryAction::AttachmentAck {
                client_id,
                transfer_id,
                next_chunk_index,
                credit_chunks,
            })
        }
        SealedPayloadV1::AttachmentFinish {
            transfer_id,
            total_size,
            total_chunks,
            sha256,
        } => {
            let attachment = attachments
                .remove(&client_id)
                .ok_or_else(|| "Live Share joiner finished an unknown attachment".to_owned())?;
            if attachment.transfer_id != transfer_id {
                return Err("Live Share joiner finished the wrong attachment".to_owned());
            }
            let computed_sha: [u8; 32] = Sha256::digest(&attachment.bytes).into();
            let reason = attachment.invalid_reason.or_else(|| {
                (total_size != attachment.declared_size
                    || total_chunks != attachment.total_chunks
                    || attachment.next_chunk_index != attachment.total_chunks
                    || u64::try_from(attachment.bytes.len()).ok() != Some(attachment.declared_size))
                .then_some(AttachmentAbortReason::InvalidMetadata)
            });
            let reason = reason.or_else(|| {
                (computed_sha != sha256).then_some(AttachmentAbortReason::IntegrityMismatch)
            });
            if let Some(reason) = reason {
                return Ok(HostBinaryAction::AttachmentRejected {
                    client_id,
                    transfer_id,
                    display_name: attachment.display_name,
                    total_size: attachment.declared_size,
                    reason,
                });
            }
            Ok(HostBinaryAction::AttachmentReady(attachment))
        }
        SealedPayloadV1::SessionInfo { .. }
        | SealedPayloadV1::HostOutput { .. }
        | SealedPayloadV1::TerminalResize { .. }
        | SealedPayloadV1::TerminalSnapshotBegin { .. }
        | SealedPayloadV1::TerminalSnapshotChunk { .. }
        | SealedPayloadV1::TerminalSnapshotFinish { .. }
        | SealedPayloadV1::FileFetchResponse { .. }
        | SealedPayloadV1::ExecutionCapabilities { .. }
        | SealedPayloadV1::ExecutionRequest { .. }
        | SealedPayloadV1::ExecutionEvent { .. }
        | SealedPayloadV1::CapabilityRequest { .. }
        | SealedPayloadV1::CapabilityEvent { .. }
        | SealedPayloadV1::TranscriptResponse { .. } => {
            Err("Live Share joiner sent a host-only encrypted payload".to_owned())
        }
    }
}

async fn send_attachment_ack(
    socket: &mut HostSocket,
    route_sequences: &mut RouteSequences,
    context: &HostRunContext,
    client_id: ClientId,
    transfer_id: TransferId,
    next_chunk_index: u32,
    credit_chunks: u32,
) -> Result<(), String> {
    send_sealed(
        socket,
        route_sequences,
        context,
        RouteMetadataV1::AttachmentAck {
            transfer_id,
            client_id,
            next_chunk_index,
            credit_chunks,
        },
        SealedPayloadV1::AttachmentAck {
            transfer_id,
            next_chunk_index,
            credit_chunks,
        },
    )
    .await
}

async fn send_attachment_result(
    socket: &mut HostSocket,
    route_sequences: &mut RouteSequences,
    context: &HostRunContext,
    client_id: ClientId,
    transfer_id: TransferId,
    result: AttachmentResultV1,
) -> Result<(), String> {
    send_sealed(
        socket,
        route_sequences,
        context,
        RouteMetadataV1::AttachmentResult {
            transfer_id,
            client_id,
        },
        SealedPayloadV1::AttachmentResult {
            transfer_id,
            result,
        },
    )
    .await
}

/// Answer one viewer's transcript request (ADR-0287): read in
/// `spawn_blocking`, at most [`HOST_TRANSCRIPT_READS_PER_JOINER`] at once per
/// viewer; the answer goes out from the host loop when the read completes.
async fn start_host_transcript_read(
    socket: &mut HostSocket,
    route_sequences: &mut RouteSequences,
    reads: &mut HashSet<(ClientId, RequestId)>,
    completion_sender: &mpsc::UnboundedSender<HostTranscriptCompletion>,
    context: &HostRunContext,
    client_id: ClientId,
    request: TranscriptRequestV1,
) -> Result<(), String> {
    let source = {
        let mut state = context
            .transcript
            .lock()
            .map_err(|_| "sharing transcript state is unavailable".to_owned())?;
        state.last_request = Some(std::time::Instant::now());
        if state.holds_answers() {
            return Ok(());
        }
        state.source.clone()
    };
    let input_idle_ms = host_input_idle_ms(&context.activity);
    let in_flight = reads
        .iter()
        .filter(|(candidate, _)| *candidate == client_id)
        .count();
    if in_flight >= HOST_TRANSCRIPT_READS_PER_JOINER
        || !reads.insert((client_id, request.request_id))
    {
        let response = TranscriptResponseV1 {
            request_id: request.request_id,
            binding: source.binding,
            status: source.status.map(status_hint_to_wire),
            input_idle_ms,
            read: TranscriptReadV1::Failed {
                reason: "busy".to_owned(),
            },
        };
        return send_transcript_response(socket, route_sequences, context, client_id, response)
            .await;
    }
    let completion_sender = completion_sender.clone();
    let _task = tokio::task::spawn_blocking(move || {
        let response = answer_transcript_request(&source, &request, input_idle_ms);
        let _sent = completion_sender.send(HostTranscriptCompletion {
            client_id,
            response,
        });
    });
    Ok(())
}

fn host_input_idle_ms(activity: &SessionActivity) -> Option<u64> {
    activity.ms_since_human_input(u64::try_from(crate::config::epoch_ms()).unwrap_or(0))
}

/// The host's answer to one transcript request, from the shared session's
/// current source. Blocking: it reads the transcript.
fn answer_transcript_request(
    source: &HostTranscriptSource,
    request: &TranscriptRequestV1,
    input_idle_ms: Option<u64>,
) -> TranscriptResponseV1 {
    let read = match (&source.binding, &source.location) {
        (bound, _)
            if request
                .binding
                .as_ref()
                .is_some_and(|wanted| bound.as_ref() != Some(wanted)) =>
        {
            TranscriptReadV1::BindingChanged
        }
        (None, _) => TranscriptReadV1::Unbound,
        (Some(_), None) => TranscriptReadV1::Missing,
        (Some(_), Some(location)) => read_transcript_range(location, request),
    };
    TranscriptResponseV1 {
        request_id: request.request_id,
        binding: source.binding.clone(),
        status: source.status.map(status_hint_to_wire),
        input_idle_ms,
        read,
    }
}

fn read_transcript_range(
    location: &TranscriptLocation,
    request: &TranscriptRequestV1,
) -> TranscriptReadV1 {
    let read = if request.max_bytes == 0 {
        crate::session_connect::probe_length(location).map(|file_len| (file_len, Vec::new()))
    } else {
        let cap = usize::try_from(request.max_bytes)
            .unwrap_or(BULK_CHUNK_MAX_BYTES)
            .min(BULK_CHUNK_MAX_BYTES);
        crate::session_connect::read_range(location, request.offset, cap)
            .map(|read| (read.file_len, read.bytes))
    };
    match read {
        Ok((file_len, bytes)) => {
            // A file that grew between its length and its read still names
            // a length that covers the bytes sent.
            let end = request
                .offset
                .saturating_add(u64::try_from(bytes.len()).unwrap_or(u64::MAX));
            let file_len = if bytes.is_empty() {
                file_len
            } else {
                file_len.max(end)
            };
            TranscriptReadV1::Bytes { file_len, bytes }
        }
        Err(ReadError::Missing) => TranscriptReadV1::Missing,
        Err(ReadError::Failed(reason)) => TranscriptReadV1::Failed {
            reason: transcript_failure_reason(&reason),
        },
    }
}

/// A read failure as the wire carries it: no NUL, not empty, at most
/// [`TRANSCRIPT_REASON_MAX_BYTES`].
fn transcript_failure_reason(reason: &str) -> String {
    let reason = reason.replace('\0', " ");
    let reason = reason.trim();
    if reason.is_empty() {
        return "the transcript could not be read".to_owned();
    }
    truncate_utf8(reason.to_owned(), TRANSCRIPT_REASON_MAX_BYTES)
}

async fn send_transcript_response(
    socket: &mut HostSocket,
    route_sequences: &mut RouteSequences,
    context: &HostRunContext,
    client_id: ClientId,
    response: TranscriptResponseV1,
) -> Result<(), String> {
    send_sealed(
        socket,
        route_sequences,
        context,
        RouteMetadataV1::TranscriptResponse {
            target_client_id: client_id,
        },
        SealedPayloadV1::TranscriptResponse { response },
    )
    .await
}

fn spawn_host_file_fetch_prepare(
    client_id: ClientId,
    transfer_id: TransferId,
    kind: FileFetchKindV1,
    text: String,
    context: &HostRunContext,
    completion_sender: mpsc::UnboundedSender<HostFileFetchCompletion>,
) {
    let target = context.attachment_target.clone();
    let sid = context.sid;
    let requested_name = text.clone();
    let _task = tokio::task::spawn_blocking(move || {
        let result = prepare_host_file_fetch(sid, client_id, transfer_id, kind, &text, &target);
        let _sent = completion_sender.send(HostFileFetchCompletion {
            client_id,
            transfer_id,
            requested_name,
            result,
        });
    });
}

fn prepare_host_file_fetch(
    sid: SessionId,
    client_id: ClientId,
    transfer_id: TransferId,
    kind: FileFetchKindV1,
    text: &str,
    target: &HostAttachmentTarget,
) -> Result<PreparedFileFetch, HostFileFetchFailure> {
    let token_kind = token_kind_for_file_fetch(kind);
    let link_target = match &target.dock_target {
        DockTarget::Local => muxdock_core::pathlink::LinkTarget::Local {
            cwd: target.local_cwd.to_string_lossy().into_owned(),
        },
        DockTarget::Ssh {
            host_arg,
            port,
            project_path,
        } => {
            if token_kind == TokenKind::Tilde {
                return Err(file_fetch_failure(
                    AttachmentAbortReason::UnsupportedTarget,
                    "SSH home-relative paths are not supported for Live Share downloads",
                ));
            }
            muxdock_core::pathlink::LinkTarget::Remote {
                host_arg: host_arg.clone(),
                port: *port,
                project_path: project_path.clone(),
            }
        }
        DockTarget::Wsl { .. } | DockTarget::Unsupported => {
            return Err(file_fetch_failure(
                AttachmentAbortReason::UnsupportedTarget,
                "Live Share file download is not supported for this host target",
            ));
        }
    };
    let token = Token {
        kind: token_kind,
        text: text.to_owned(),
        line: None,
    };
    match muxdock_core::pathlink::resolve(&token, &link_target) {
        muxdock_core::pathlink::ResolvedOpen::LocalPath(path) => prepare_local_file_fetch(&path),
        muxdock_core::pathlink::ResolvedOpen::RemotePath {
            host_arg,
            port,
            remote_abs,
        } => prepare_remote_file_fetch(sid, client_id, transfer_id, &host_arg, port, &remote_abs),
        muxdock_core::pathlink::ResolvedOpen::Url(_)
        | muxdock_core::pathlink::ResolvedOpen::RelayPath(_)
        | muxdock_core::pathlink::ResolvedOpen::Unsupported => Err(file_fetch_failure(
            AttachmentAbortReason::UnsupportedTarget,
            "clickable token does not resolve to a host file",
        )),
    }
}

fn prepare_local_file_fetch(path: &Path) -> Result<PreparedFileFetch, HostFileFetchFailure> {
    let metadata = fs::metadata(path).map_err(|error| {
        let reason = if error.kind() == std::io::ErrorKind::NotFound {
            AttachmentAbortReason::NotFound
        } else {
            AttachmentAbortReason::ReadFailed
        };
        file_fetch_failure(reason, format!("read {}: {error}", path.display()))
    })?;
    if !metadata.is_file() {
        return Err(file_fetch_failure(
            AttachmentAbortReason::NotRegularFile,
            format!("{} is not a regular file", path.display()),
        ));
    }
    validate_file_fetch_size(metadata.len())?;
    let display_name = path.file_name().map_or_else(
        || "download".to_owned(),
        |name| name.to_string_lossy().into_owned(),
    );
    validate_file_fetch_name(&display_name)?;
    let data = read_file_fetch_bounded(path)?;
    if u64::try_from(data.len()).ok() != Some(metadata.len()) {
        return Err(file_fetch_failure(
            AttachmentAbortReason::IntegrityMismatch,
            format!("{} changed while it was being read", path.display()),
        ));
    }
    prepared_file_fetch(&display_name, data)
}

#[allow(clippy::too_many_arguments)]
fn prepare_remote_file_fetch(
    sid: SessionId,
    client_id: ClientId,
    transfer_id: TransferId,
    host_arg: &str,
    port: Option<u16>,
    remote_abs: &str,
) -> Result<PreparedFileFetch, HostFileFetchFailure> {
    let display_name = remote_abs
        .rsplit('/')
        .find(|part| !part.is_empty())
        .unwrap_or("download")
        .to_owned();
    validate_file_fetch_name(&display_name)?;
    let mut client = crate::config::spawn_helper_pub(host_arg, port).map_err(|error| {
        file_fetch_failure(
            AttachmentAbortReason::HostUnavailable,
            format!("connect to SSH file helper: {error}"),
        )
    })?;
    client
        .handshake(crate::config::helper_version())
        .map_err(|error| {
            file_fetch_failure(
                AttachmentAbortReason::HostUnavailable,
                format!("start SSH file helper: {error}"),
            )
        })?;
    let stat = client.stat(remote_abs).map_err(|error| {
        let detail = error.to_string();
        let reason = if detail.starts_with("not found:") {
            AttachmentAbortReason::NotFound
        } else {
            AttachmentAbortReason::ReadFailed
        };
        file_fetch_failure(reason, format!("stat remote file {remote_abs}: {detail}"))
    })?;
    if stat.is_dir || stat.mode & 0o170_000 != 0o100_000 {
        return Err(file_fetch_failure(
            AttachmentAbortReason::NotRegularFile,
            format!("{remote_abs} is not a regular file"),
        ));
    }
    validate_file_fetch_size(stat.size)?;

    let temp = HostFetchTemp::create(sid, client_id, transfer_id)?;
    client
        .download_with_limit(remote_abs, &temp.path, ATTACHMENT_MAX_BYTES)
        .map_err(|error| {
            let detail = error.to_string();
            let reason = if detail.contains("download exceeds") {
                AttachmentAbortReason::TooLarge
            } else {
                AttachmentAbortReason::ReadFailed
            };
            file_fetch_failure(
                reason,
                format!("download remote file {remote_abs}: {detail}"),
            )
        })?;
    let _shutdown = client.shutdown();
    let local_metadata = fs::metadata(&temp.path).map_err(|error| {
        file_fetch_failure(
            AttachmentAbortReason::ReadFailed,
            format!("inspect downloaded file {}: {error}", temp.path.display()),
        )
    })?;
    if !local_metadata.is_file() {
        return Err(file_fetch_failure(
            AttachmentAbortReason::NotRegularFile,
            "SSH helper did not produce a regular file",
        ));
    }
    validate_file_fetch_size(local_metadata.len())?;
    if local_metadata.len() != stat.size {
        return Err(file_fetch_failure(
            AttachmentAbortReason::IntegrityMismatch,
            format!("remote file {remote_abs} changed while it was downloading"),
        ));
    }
    let data = read_file_fetch_bounded(&temp.path)?;
    if u64::try_from(data.len()).ok() != Some(stat.size) {
        return Err(file_fetch_failure(
            AttachmentAbortReason::IntegrityMismatch,
            format!("remote file {remote_abs} changed while it was being read"),
        ));
    }
    prepared_file_fetch(&display_name, data)
}

struct HostFetchTemp {
    path: PathBuf,
    directory: PathBuf,
}

impl HostFetchTemp {
    fn create(
        sid: SessionId,
        client_id: ClientId,
        transfer_id: TransferId,
    ) -> Result<Self, HostFileFetchFailure> {
        let client_dir = std::env::temp_dir()
            .join("muxdock")
            .join("live-share-source")
            .join(sid.to_base64url())
            .join(client_id.to_base64url());
        fs::create_dir_all(&client_dir).map_err(|error| {
            file_fetch_failure(
                AttachmentAbortReason::StagingFailed,
                format!("create host file staging directory: {error}"),
            )
        })?;
        let directory = client_dir.join(transfer_id.to_base64url());
        fs::create_dir(&directory).map_err(|error| {
            file_fetch_failure(
                AttachmentAbortReason::StagingFailed,
                format!("create unique host file staging directory: {error}"),
            )
        })?;
        Ok(Self {
            path: directory.join("download.part"),
            directory,
        })
    }
}

impl Drop for HostFetchTemp {
    fn drop(&mut self) {
        let _removed = fs::remove_file(&self.path);
        let _removed = fs::remove_dir(&self.directory);
    }
}

fn prepared_file_fetch(
    display_name: &str,
    data: Vec<u8>,
) -> Result<PreparedFileFetch, HostFileFetchFailure> {
    validate_file_fetch_size(u64::try_from(data.len()).unwrap_or(u64::MAX))?;
    validate_file_fetch_name(display_name)?;
    let total_chunks = attachment_total_chunks(data.len())
        .map_err(|detail| file_fetch_failure(AttachmentAbortReason::InvalidMetadata, detail))?;
    let sha256 = Sha256::digest(&data).into();
    Ok(PreparedFileFetch {
        display_name: sanitize_attachment_name(display_name),
        mime: None,
        data,
        sha256,
        total_chunks,
    })
}

fn validate_file_fetch_size(size: u64) -> Result<(), HostFileFetchFailure> {
    if size > ATTACHMENT_MAX_BYTES {
        return Err(file_fetch_failure(
            AttachmentAbortReason::TooLarge,
            format!(
                "file exceeds the {} MiB Live Share limit",
                ATTACHMENT_MAX_BYTES / (1024 * 1024)
            ),
        ));
    }
    Ok(())
}

fn read_file_fetch_bounded(path: &Path) -> Result<Vec<u8>, HostFileFetchFailure> {
    let file = fs::File::open(path).map_err(|error| {
        file_fetch_failure(
            AttachmentAbortReason::ReadFailed,
            format!("open {}: {error}", path.display()),
        )
    })?;
    let limit = ATTACHMENT_MAX_BYTES.saturating_add(1);
    let mut data = Vec::new();
    file.take(limit).read_to_end(&mut data).map_err(|error| {
        file_fetch_failure(
            AttachmentAbortReason::ReadFailed,
            format!("read {}: {error}", path.display()),
        )
    })?;
    validate_file_fetch_size(u64::try_from(data.len()).unwrap_or(u64::MAX))?;
    Ok(data)
}

fn validate_file_fetch_name(name: &str) -> Result<(), HostFileFetchFailure> {
    let name = sanitize_attachment_name(name);
    if !muxdock_core::pathopen::is_recognized_safe(&name) {
        return Err(file_fetch_failure(
            AttachmentAbortReason::UnsafeType,
            "file type is not recognized as safe to open",
        ));
    }
    Ok(())
}

fn file_fetch_failure(
    reason: AttachmentAbortReason,
    detail: impl Into<String>,
) -> HostFileFetchFailure {
    HostFileFetchFailure {
        reason,
        detail: detail.into(),
    }
}

async fn send_file_fetch_response(
    socket: &mut HostSocket,
    route_sequences: &mut RouteSequences,
    context: &HostRunContext,
    client_id: ClientId,
    transfer_id: TransferId,
    response: FileFetchResponseV1,
) -> Result<(), String> {
    let declared_size = match &response {
        FileFetchResponseV1::Offered { declared_size, .. } => Some(*declared_size),
        FileFetchResponseV1::Rejected { .. } => None,
    };
    send_sealed(
        socket,
        route_sequences,
        context,
        RouteMetadataV1::FileFetchResponse {
            transfer_id,
            client_id,
            declared_size,
        },
        SealedPayloadV1::FileFetchResponse {
            transfer_id,
            response,
        },
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn send_host_file_fetch_window(
    socket: &mut HostSocket,
    route_sequences: &mut RouteSequences,
    attachments: &mut HostAttachmentRuntime,
    context: &HostRunContext,
    client_id: ClientId,
    transfer_id: TransferId,
    next_chunk_index: u32,
    credit_chunks: u32,
) -> Result<(), String> {
    let current = attachments
        .fetch_outgoing
        .get_mut(&client_id)
        .ok_or_else(|| "Live Share joiner acknowledged an unknown file fetch".to_owned())?;
    if current.transfer_id != transfer_id
        || current.finish_sent
        || next_chunk_index < current.acknowledged_chunks
        || next_chunk_index > current.sent_chunks
        || credit_chunks > context.attachment_credit_chunks
        || credit_chunks > ATTACHMENT_CREDIT_MAX_CHUNKS
    {
        return Err("Live Share joiner sent an invalid file-fetch acknowledgement".to_owned());
    }
    let credit_end = next_chunk_index
        .checked_add(credit_chunks)
        .ok_or_else(|| "Live Share joiner sent an invalid file-fetch window".to_owned())?;
    if credit_end > current.total_chunks || credit_end < current.sent_chunks {
        return Err("Live Share joiner sent an invalid file-fetch window".to_owned());
    }
    current.acknowledged_chunks = next_chunk_index;
    while current.sent_chunks < credit_end {
        let chunk_index = current.sent_chunks;
        let start = usize::try_from(chunk_index)
            .ok()
            .and_then(|index| index.checked_mul(BULK_CHUNK_MAX_BYTES))
            .ok_or_else(|| "file-fetch chunk offset overflowed".to_owned())?;
        let end = start
            .saturating_add(BULK_CHUNK_MAX_BYTES)
            .min(current.data.len());
        let bytes = current.data[start..end].to_vec();
        let plaintext_len =
            u32::try_from(bytes.len()).map_err(|_| "file-fetch chunk is too large".to_owned())?;
        send_sealed(
            socket,
            route_sequences,
            context,
            RouteMetadataV1::AttachmentChunk {
                transfer_id,
                client_id,
                chunk_index,
                plaintext_len,
            },
            SealedPayloadV1::AttachmentChunk {
                transfer_id,
                chunk_index,
                bytes,
            },
        )
        .await?;
        current.sent_chunks = current
            .sent_chunks
            .checked_add(1)
            .ok_or_else(|| "file-fetch chunk sequence is exhausted".to_owned())?;
        set_host_file_fetch(
            &context.status,
            Some(LiveShareFileFetchDisplay {
                name: current.display_name.clone(),
                phase: LiveShareFileFetchPhase::Sending,
                completed_bytes: attachment_bytes_through(
                    current.sent_chunks,
                    current.total_size(),
                ),
                total_bytes: current.total_size(),
            }),
        );
    }
    if current.acknowledged_chunks == current.total_chunks
        && current.sent_chunks == current.total_chunks
    {
        send_sealed(
            socket,
            route_sequences,
            context,
            RouteMetadataV1::AttachmentFinish {
                transfer_id,
                client_id,
            },
            SealedPayloadV1::AttachmentFinish {
                transfer_id,
                total_size: current.total_size(),
                total_chunks: current.total_chunks,
                sha256: current.sha256,
            },
        )
        .await?;
        current.finish_sent = true;
        set_host_file_fetch(
            &context.status,
            Some(LiveShareFileFetchDisplay {
                name: current.display_name.clone(),
                phase: LiveShareFileFetchPhase::Verifying,
                completed_bytes: current.total_size(),
                total_bytes: current.total_size(),
            }),
        );
    }
    Ok(())
}

fn finish_host_file_fetch(
    outgoing: &mut HashMap<ClientId, OutgoingFileFetch>,
    client_id: ClientId,
    transfer_id: TransferId,
    result: &AttachmentResultV1,
    context: &HostRunContext,
) -> Result<(), String> {
    let current = outgoing
        .get(&client_id)
        .ok_or_else(|| "Live Share joiner completed an unknown file fetch".to_owned())?;
    if current.transfer_id != transfer_id || !current.finish_sent {
        return Err("Live Share joiner completed the wrong file fetch".to_owned());
    }
    if let AttachmentResultV1::Accepted { reference } = result
        && reference != "downloaded"
    {
        return Err("Live Share joiner returned an invalid download reference".to_owned());
    }
    let Some(current) = outgoing.remove(&client_id) else {
        return Err("Live Share file-fetch state disappeared".to_owned());
    };
    let phase = match result {
        AttachmentResultV1::Accepted { .. } => LiveShareFileFetchPhase::Completed,
        AttachmentResultV1::Rejected { reason } => {
            LiveShareFileFetchPhase::Failed(attachment_abort_message(*reason))
        }
    };
    let total_size = current.total_size();
    set_host_file_fetch(
        &context.status,
        Some(LiveShareFileFetchDisplay {
            name: current.display_name,
            phase,
            completed_bytes: total_size,
            total_bytes: total_size,
        }),
    );
    Ok(())
}

fn spawn_attachment_ingest(
    attachment: IncomingAttachment,
    context: &HostRunContext,
    completion_sender: mpsc::UnboundedSender<HostAttachmentCompletion>,
) {
    let target = context.attachment_target.clone();
    let writer = Arc::clone(&context.writer);
    let terminal = Arc::clone(&context.terminal);
    let activity = Arc::clone(&context.activity);
    let _task = tokio::task::spawn_blocking(move || {
        let client_id = attachment.client_id;
        let transfer_id = attachment.transfer_id;
        let display_name = attachment.display_name.clone();
        let total_size = attachment.declared_size;
        let (result, detail) =
            ingest_host_attachment(attachment, &target, &writer, &terminal, &activity);
        let _sent = completion_sender.send(HostAttachmentCompletion {
            client_id,
            transfer_id,
            display_name,
            total_size,
            result,
            detail,
        });
    });
}

fn ingest_host_attachment(
    attachment: IncomingAttachment,
    target: &HostAttachmentTarget,
    writer: &Arc<Mutex<Box<dyn Write + Send>>>,
    terminal: &TerminalRuntime,
    activity: &Arc<SessionActivity>,
) -> (AttachmentResultV1, Option<String>) {
    let suggested_name = unique_attachment_name(&attachment.display_name, attachment.transfer_id);
    let item = IngestItem::Bytes {
        data: attachment.bytes,
        suggested_name,
    };
    let mut used_names = HashSet::new();
    let Resolution::Plan(plan) = ingest::resolve_ref(&item, &target.dock_target, &mut used_names)
    else {
        return rejected_ingest("drop/paste is not supported for the host target");
    };
    let ssh = match &target.dock_target {
        DockTarget::Ssh { host_arg, port, .. } => Some(ingest_exec::SshDest {
            host_arg: host_arg.clone(),
            port: *port,
        }),
        _ => None,
    };
    let exec_context = ingest_exec::ExecCtx {
        local_cwd: target.local_cwd.clone(),
        ssh,
        progress: None,
    };
    let references = match ingest_exec::execute(&[plan], &exec_context) {
        Ok(references) => references,
        Err(error) => return rejected_ingest(error),
    };
    let Some(reference) = references.into_iter().next() else {
        return rejected_ingest("attachment ingest produced no reference");
    };
    if reference.is_empty() || reference.len() > RESULT_REFERENCE_MAX_BYTES {
        return rejected_ingest("attachment ingest produced an invalid reference");
    }
    let text = ingest::assemble_inject_text(std::slice::from_ref(&reference));
    let bytes = attachment_reference_bytes(&text, terminal);
    let write_result = activity
        .write_user_input(&terminal.screen(), writer, &bytes)
        .map_err(|error| format!("host PTY input failed: {error}"));
    if let Err(error) = write_result {
        return rejected_ingest(error);
    }
    (AttachmentResultV1::Accepted { reference }, None)
}

/// Keep repeated uploads of the same basename from overwriting one another
/// when they reach the Host in separate ingest batches. The transfer ID is
/// opaque to the user but gives each staged file a stable unique suffix.
fn unique_attachment_name(name: &str, transfer_id: TransferId) -> String {
    let encoded = transfer_id.to_base64url();
    let suffix = &encoded[..8];
    let path = Path::new(name);
    let stem = path.file_stem().map_or_else(
        || "attachment".to_owned(),
        |value| value.to_string_lossy().into_owned(),
    );
    let extension = path
        .extension()
        .map(|value| value.to_string_lossy().into_owned())
        .filter(|value| !value.is_empty());
    let candidate = extension.map_or_else(
        || format!("{stem}-{suffix}"),
        |extension| format!("{stem}-{suffix}.{extension}"),
    );
    sanitize_attachment_name(&candidate)
}

/// Encode an attachment reference as one paste for the host terminal's
/// current input modes, matching the local drop/paste path. Raw bytes make an
/// agent TUI read the leading `@` as typed input and open its file search.
fn attachment_reference_bytes(text: &str, terminal: &TerminalRuntime) -> Vec<u8> {
    let modes = terminal
        .screen()
        .lock()
        .map_or_default(|screen| *screen.modes());
    muxdock_core::vt::paste::encode(text, modes.bracketed_paste, modes.win32_input_mode, false)
}

fn rejected_ingest(detail: impl Into<String>) -> (AttachmentResultV1, Option<String>) {
    (
        AttachmentResultV1::Rejected {
            reason: AttachmentAbortReason::IngestFailed,
        },
        Some(detail.into()),
    )
}

fn spawn_snapshot_job(terminal: Arc<TerminalRuntime>, generation: u64, client_id: ClientId) {
    let _snapshot_task = tokio::task::spawn_blocking(move || {
        let result = match terminal.encode_snapshot_for_share(generation) {
            Ok((base_terminal_seq, encoded)) => terminal.enqueue_snapshot_for_share(
                generation,
                client_id,
                base_terminal_seq,
                encoded,
            ),
            Err(error) => {
                terminal.record_host_share_failure(generation, false, error.clone());
                Err(error)
            }
        };
        if let Err(error) = result {
            eprintln!("[muxdock] Live Share host snapshot failed: {error}");
        }
    });
}

async fn send_session_info(
    socket: &mut HostSocket,
    route_sequences: &mut RouteSequences,
    context: &HostRunContext,
    metadata: SessionMetadataV1,
) -> Result<(), String> {
    send_sealed(
        socket,
        route_sequences,
        context,
        RouteMetadataV1::SessionInfo,
        SealedPayloadV1::SessionInfo {
            title: context
                .label
                .clone()
                .unwrap_or_else(|| "MuxDock session".to_owned()),
            tool: context.tool.clone(),
            metadata: Box::new(metadata),
        },
    )
    .await
}

async fn send_terminal_outbound(
    socket: &mut HostSocket,
    context: &HostRunContext,
    route_sequences: &mut RouteSequences,
    output_encoder: &mut OutputEncoderV1,
    outbound: HostTerminalOutbound,
) -> Result<(), String> {
    match outbound {
        HostTerminalOutbound::Output {
            terminal_seq,
            reset,
            bytes,
        } => {
            let encoded = output_encoder
                .encode(&bytes, reset)
                .map_err(|error| format!("Live Share output could not be compressed: {error}"))?;
            let plaintext_len = u32::try_from(encoded.bytes.len())
                .map_err(|_| "PTY output exceeds the sharing frame limit".to_owned())?;
            if output_encoder.frames().is_multiple_of(1024) {
                log_output_compression(output_encoder, "progress");
            }
            send_sealed(
                socket,
                route_sequences,
                context,
                RouteMetadataV1::HostOutput {
                    terminal_seq,
                    plaintext_len,
                },
                SealedPayloadV1::HostOutput {
                    terminal_seq,
                    reset: encoded.reset,
                    decoded_len: encoded.decoded_len,
                    bytes: encoded.bytes,
                },
            )
            .await
        }
        HostTerminalOutbound::Resize {
            terminal_seq,
            cols,
            rows,
        } => {
            send_sealed(
                socket,
                route_sequences,
                context,
                RouteMetadataV1::TerminalResize { terminal_seq },
                SealedPayloadV1::TerminalResize {
                    terminal_seq,
                    cols,
                    rows,
                },
            )
            .await
        }
        HostTerminalOutbound::Snapshot {
            client_id,
            base_terminal_seq,
            encoded,
        } => {
            send_snapshot(
                socket,
                route_sequences,
                context,
                client_id,
                base_terminal_seq,
                &encoded,
            )
            .await
        }
    }
}

async fn send_snapshot(
    socket: &mut HostSocket,
    route_sequences: &mut RouteSequences,
    context: &HostRunContext,
    client_id: ClientId,
    base_terminal_seq: TerminalSeq,
    encoded: &EncodedSnapshotV1,
) -> Result<(), String> {
    let snapshot_id =
        SnapshotId::generate().map_err(|_| "could not generate a snapshot ID".to_owned())?;
    let descriptor = encoded.descriptor();
    let total_chunks = descriptor
        .total_chunks()
        .map_err(|error| format!("terminal snapshot is invalid: {error}"))?;
    send_sealed(
        socket,
        route_sequences,
        context,
        RouteMetadataV1::TerminalSnapshotBegin {
            snapshot_id,
            target_client_id: client_id,
            base_terminal_seq,
            format_version: descriptor.format_version,
            compressed_size: descriptor.compressed_size,
        },
        SealedPayloadV1::TerminalSnapshotBegin {
            snapshot_id,
            base_terminal_seq,
            format_version: descriptor.format_version,
            compressed_size: descriptor.compressed_size,
            decoded_size: descriptor.decoded_size,
            sha256: descriptor.sha256,
        },
    )
    .await?;
    for chunk in encoded.chunks() {
        let plaintext_len = u32::try_from(chunk.bytes.len())
            .map_err(|_| "terminal snapshot chunk is too large".to_owned())?;
        send_sealed(
            socket,
            route_sequences,
            context,
            RouteMetadataV1::TerminalSnapshotChunk {
                snapshot_id,
                target_client_id: client_id,
                chunk_index: chunk.index,
                plaintext_len,
            },
            SealedPayloadV1::TerminalSnapshotChunk {
                snapshot_id,
                chunk_index: chunk.index,
                bytes: chunk.bytes.to_vec(),
            },
        )
        .await?;
    }
    send_sealed(
        socket,
        route_sequences,
        context,
        RouteMetadataV1::TerminalSnapshotFinish {
            snapshot_id,
            target_client_id: client_id,
            total_chunks,
        },
        SealedPayloadV1::TerminalSnapshotFinish {
            snapshot_id,
            total_chunks,
        },
    )
    .await
}

async fn send_sealed(
    socket: &mut HostSocket,
    route_sequences: &mut RouteSequences,
    context: &HostRunContext,
    metadata: RouteMetadataV1,
    payload: SealedPayloadV1,
) -> Result<(), String> {
    let route_seq = route_sequences.next(metadata.route())?;
    let envelope = sealed::seal(
        &context.room_key,
        context.sid,
        SenderId::Host,
        route_seq,
        metadata,
        &payload,
    )
    .map_err(|error| format!("could not encrypt Live Share data: {error}"))?;
    let encoded = sealed::encode(&envelope)
        .map_err(|error| format!("could not encode Live Share data: {error}"))?;
    send_ws(socket, Message::Binary(encoded.into())).await
}

async fn send_control(socket: &mut HostSocket, frame: &ControlFrameV1) -> Result<(), String> {
    let encoded = muxdock_share_proto::control::encode(frame)
        .map_err(|_| "could not encode Live Share control data".to_owned())?;
    send_ws(socket, Message::Text(encoded.into())).await
}

async fn send_ws(socket: &mut HostSocket, message: Message) -> Result<(), String> {
    time::timeout(WRITE_TIMEOUT, socket.send(message))
        .await
        .map_err(|_| "Live Share broker write timed out".to_owned())?
        .map_err(|error| format!("Live Share broker write failed: {error}"))
}

fn update_presence(status: &Arc<Mutex<HostShareStatus>>, clients: &[ClientPresence]) {
    if let Ok(mut status) = status.lock() {
        status.viewer_count = clients.len();
        status.active_viewer_count = clients
            .iter()
            .filter(|client| client.phase == JoinerPhase::Active)
            .count();
    }
    crate::redraw_signal::notify();
}

fn replace_invite(status: &Arc<Mutex<HostShareStatus>>, invite: Invite) {
    if let Ok(mut status) = status.lock() {
        status.invite = Some(invite);
    }
    crate::redraw_signal::notify();
}

fn set_host_attachment(
    status: &Arc<Mutex<HostShareStatus>>,
    attachment: Option<LiveShareAttachmentDisplay>,
) {
    if let Ok(mut status) = status.lock() {
        if let Some(attachment) = attachment.as_ref() {
            status.file_fetch = None;
            match &attachment.phase {
                LiveShareAttachmentPhase::Failed(reason) => {
                    status.last_attachment_error = Some(format!("{}: {reason}", attachment.name));
                }
                LiveShareAttachmentPhase::Completed => {
                    status.last_attachment_error = None;
                }
                LiveShareAttachmentPhase::Queued
                | LiveShareAttachmentPhase::WaitingForHost
                | LiveShareAttachmentPhase::Sending
                | LiveShareAttachmentPhase::Processing => {}
            }
        }
        status.attachment_settled_at = note_attachment_settled(attachment.as_ref());
        status.attachment = attachment;
    }
    crate::redraw_signal::notify();
}

fn set_host_file_fetch(
    status: &Arc<Mutex<HostShareStatus>>,
    file_fetch: Option<LiveShareFileFetchDisplay>,
) {
    if let Ok(mut status) = status.lock() {
        if file_fetch.is_some() {
            status.attachment = None;
        }
        status.file_fetch = file_fetch;
    }
    crate::redraw_signal::notify();
}

fn set_ended(status: &Arc<Mutex<HostShareStatus>>, message: String) {
    if let Ok(mut status) = status.lock() {
        status.phase = HostSharePhase::Ended(message);
        status.viewer_count = 0;
        status.active_viewer_count = 0;
    }
    crate::redraw_signal::notify();
}

fn set_host_reconnecting(status: &Arc<Mutex<HostShareStatus>>, attempt: u32, reason: String) {
    if let Ok(mut status) = status.lock() {
        status.phase = HostSharePhase::Reconnecting { attempt, reason };
        status.viewer_count = 0;
        status.active_viewer_count = 0;
        status.attachment = None;
        status.file_fetch = None;
    }
    crate::redraw_signal::notify();
}

fn set_host_active(status: &Arc<Mutex<HostShareStatus>>) {
    if let Ok(mut status) = status.lock() {
        status.phase = HostSharePhase::Active;
    }
    crate::redraw_signal::notify();
}

fn set_join_attachment(
    status: &Arc<Mutex<JoinShareStatus>>,
    attachment: Option<LiveShareAttachmentDisplay>,
) {
    if let Ok(mut status) = status.lock() {
        if let Some(attachment) = attachment.as_ref() {
            status.file_fetch = None;
            match &attachment.phase {
                LiveShareAttachmentPhase::Failed(reason) => {
                    status.last_attachment_error = Some(format!("{}: {reason}", attachment.name));
                }
                LiveShareAttachmentPhase::Completed => {
                    status.last_attachment_error = None;
                }
                LiveShareAttachmentPhase::Queued
                | LiveShareAttachmentPhase::WaitingForHost
                | LiveShareAttachmentPhase::Sending
                | LiveShareAttachmentPhase::Processing => {}
            }
        }
        status.attachment_settled_at = note_attachment_settled(attachment.as_ref());
        status.attachment = attachment;
    }
    crate::redraw_signal::notify();
}

fn set_join_file_fetch(
    status: &Arc<Mutex<JoinShareStatus>>,
    file_fetch: Option<LiveShareFileFetchDisplay>,
) {
    if let Ok(mut status) = status.lock() {
        if file_fetch.is_some() {
            status.attachment = None;
        }
        status.file_fetch = file_fetch;
    }
    crate::redraw_signal::notify();
}

fn set_join_metadata(status: &Arc<Mutex<JoinShareStatus>>, metadata: LiveShareSessionMetadata) {
    let changed = status.lock().is_ok_and(|mut status| {
        if status.metadata == metadata {
            false
        } else {
            status.metadata = metadata;
            true
        }
    });
    if changed {
        JOIN_METADATA_DIRTY.store(true, Ordering::Release);
        crate::redraw_signal::notify();
    }
}

fn set_join_ended(status: &Arc<Mutex<JoinShareStatus>>, message: String) {
    if let Ok(mut status) = status.lock()
        && !matches!(status.phase, JoinSharePhase::Ended(_))
    {
        status.phase = JoinSharePhase::Ended(message);
    }
    crate::redraw_signal::notify();
}

fn set_join_reconnecting(status: &Arc<Mutex<JoinShareStatus>>, attempt: u32, reason: String) {
    if let Ok(mut status) = status.lock() {
        status.phase = JoinSharePhase::Reconnecting { attempt, reason };
        status.attachment = None;
        status.file_fetch = None;
    }
    crate::redraw_signal::notify();
}

fn set_join_active(status: &Arc<Mutex<JoinShareStatus>>) {
    if let Ok(mut status) = status.lock() {
        status.phase = JoinSharePhase::Active;
    }
    crate::redraw_signal::notify();
}

fn is_attachment_protocol_error(code: ProtocolErrorCode) -> bool {
    matches!(
        code,
        ProtocolErrorCode::AttachmentInFlight
            | ProtocolErrorCode::AttachmentTooLarge
            | ProtocolErrorCode::AttachmentProtocolError
            | ProtocolErrorCode::AttachmentWindowExceeded
    )
}

fn attachment_abort_message(reason: AttachmentAbortReason) -> String {
    match reason {
        AttachmentAbortReason::Rejected => "attachment was rejected by the host".to_owned(),
        AttachmentAbortReason::TooLarge => "attachment exceeds the broker limit".to_owned(),
        AttachmentAbortReason::InvalidMetadata => "attachment metadata is invalid".to_owned(),
        AttachmentAbortReason::InvalidChunk => "attachment data is invalid".to_owned(),
        AttachmentAbortReason::WindowExceeded => "attachment exceeded its relay window".to_owned(),
        AttachmentAbortReason::IntegrityMismatch => {
            "attachment integrity verification failed".to_owned()
        }
        AttachmentAbortReason::Timeout => "attachment transfer timed out".to_owned(),
        AttachmentAbortReason::HostUnavailable => "Live Share host is unavailable".to_owned(),
        AttachmentAbortReason::StagingFailed => "host could not stage the attachment".to_owned(),
        AttachmentAbortReason::IngestFailed => "host could not attach the file".to_owned(),
        AttachmentAbortReason::UnsupportedTarget => {
            "file download is not supported for this host target".to_owned()
        }
        AttachmentAbortReason::NotFound => "host file was not found".to_owned(),
        AttachmentAbortReason::NotRegularFile => "host path is not a regular file".to_owned(),
        AttachmentAbortReason::UnsafeType => "host file type is not safe to open".to_owned(),
        AttachmentAbortReason::ReadFailed => "host file could not be read".to_owned(),
        AttachmentAbortReason::ReceiverUnavailable => {
            "Live Share receiver is unavailable".to_owned()
        }
        AttachmentAbortReason::OpenFailed => "downloaded file could not be opened".to_owned(),
    }
}

fn protocol_error_message(code: ProtocolErrorCode) -> String {
    match code {
        ProtocolErrorCode::HostCongested => {
            "Live Share broker is congested; the underlying session is still active".to_owned()
        }
        ProtocolErrorCode::SlowConsumer => {
            "Live Share stopped because a relay queue overflowed".to_owned()
        }
        ProtocolErrorCode::RoomClosed | ProtocolErrorCode::UnknownRoom => {
            "Live Share room is already closed".to_owned()
        }
        ProtocolErrorCode::HostUnavailable => {
            "Live Share host is temporarily unavailable".to_owned()
        }
        ProtocolErrorCode::TokenRevoked | ProtocolErrorCode::InviteInvalid => {
            "Live Share invite was revoked or replaced".to_owned()
        }
        ProtocolErrorCode::ProtocolMismatch => "Live Share protocol version mismatch".to_owned(),
        ProtocolErrorCode::AuthenticationFailed => {
            "Live Share broker authentication failed".to_owned()
        }
        _ => format!("Live Share broker rejected the session: {code:?}"),
    }
}

fn room_closed_message(reason: RoomCloseReason) -> String {
    match reason {
        RoomCloseReason::HostStopped => "sharing stopped".to_owned(),
        RoomCloseReason::HostDisconnected => "Live Share host disconnected".to_owned(),
        RoomCloseReason::HostReconnectTimeout => {
            "Live Share host did not reconnect before the room expired".to_owned()
        }
        RoomCloseReason::IdleTimeout => "Live Share room expired while idle".to_owned(),
        RoomCloseReason::RelayBackpressure => {
            "Live Share stopped because the relay was congested".to_owned()
        }
        RoomCloseReason::BrokerShutdown => "Live Share broker shut down".to_owned(),
        RoomCloseReason::ProtocolError => "Live Share broker closed the room".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::panic, clippy::too_many_lines, clippy::unwrap_used)]

    use super::*;
    use std::io;

    use muxdock_broker::{config::BrokerConfig, server};
    use muxdock_core::settings::LiveShareTransportPolicy;

    #[test]
    fn a_silent_relay_counts_as_disconnected_after_two_missed_pongs() {
        let start = TokioInstant::now();
        assert!(!relay_went_silent(start, start + Duration::from_secs(44)));
        assert!(relay_went_silent(start, start + Duration::from_secs(46)));
        assert!(
            !relay_went_silent(start + Duration::from_secs(10), start),
            "an earlier `now` is not silence"
        );
        assert!(
            !joiner_disconnect_is_local(RELAY_SILENT),
            "a silent relay reconnects instead of ending the share"
        );
    }
    use muxdock_core::vt::{ScreenBuffer, ScreenSize};
    use muxdock_share_proto::{
        control::{decode as decode_control, encode as encode_control},
        snapshot_codec::{SnapshotDescriptorV1, SnapshotReassemblerV1, decode_snapshot},
    };
    use tokio::{
        io::copy_bidirectional,
        net::TcpListener,
        sync::watch,
        task::JoinHandle,
        time::{sleep, timeout},
    };

    const TEST_TIMEOUT: Duration = Duration::from_secs(3);

    struct TestBroker {
        endpoint: String,
        task: JoinHandle<io::Result<()>>,
    }

    impl TestBroker {
        async fn start() -> Self {
            Self::start_with_attachment_credit(8).await
        }

        async fn start_with_attachment_credit(attachment_credit_chunks: u32) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let endpoint = format!("ws://{address}/ws");
            let mut config = BrokerConfig::default();
            config.server.listen = address;
            config.server.public_ws_url.clone_from(&endpoint);
            config.limits.unauthenticated_timeout_seconds = 1;
            config.limits.attachment_credit_chunks = attachment_credit_chunks;
            let task = tokio::spawn(server::serve(listener, config));
            Self { endpoint, task }
        }

        async fn connect(&self) -> HostSocket {
            let (socket, response) = connect_broker(&self.endpoint).await.unwrap();
            assert_eq!(response.status().as_u16(), 101);
            socket
        }
    }

    impl Drop for TestBroker {
        fn drop(&mut self) {
            self.task.abort();
        }
    }

    struct TestDisconnectProxy {
        endpoint: String,
        paused: watch::Sender<bool>,
        drop_host: Option<oneshot::Sender<()>>,
        task: JoinHandle<()>,
    }

    impl TestDisconnectProxy {
        async fn start(target_endpoint: &str) -> Self {
            let target_url = Url::parse(target_endpoint).unwrap();
            let target = format!(
                "{}:{}",
                target_url.host_str().unwrap(),
                target_url.port().unwrap()
            );
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let endpoint = format!("ws://{}/ws", listener.local_addr().unwrap());
            let (paused, paused_receiver) = watch::channel(false);
            let (drop_host, drop_host_receiver) = oneshot::channel();
            let task = tokio::spawn(async move {
                let mut accepted = 0_u64;
                let mut drop_host_receiver = Some(drop_host_receiver);
                loop {
                    let Ok((mut client, _address)) = listener.accept().await else {
                        return;
                    };
                    accepted = accepted.saturating_add(1);
                    let target = target.clone();
                    if accepted == 1 {
                        let mut drop_host_receiver = drop_host_receiver.take().unwrap();
                        tokio::spawn(async move {
                            let Ok(mut upstream) = TcpStream::connect(target).await else {
                                return;
                            };
                            tokio::select! {
                                _ = copy_bidirectional(&mut client, &mut upstream) => {}
                                _ = &mut drop_host_receiver => {}
                            }
                        });
                        continue;
                    }

                    let mut paused_receiver = paused_receiver.clone();
                    tokio::spawn(async move {
                        loop {
                            let is_paused = *paused_receiver.borrow_and_update();
                            if !is_paused {
                                break;
                            }
                            if paused_receiver.changed().await.is_err() {
                                return;
                            }
                        }
                        let Ok(mut upstream) = TcpStream::connect(target).await else {
                            return;
                        };
                        let _copied = copy_bidirectional(&mut client, &mut upstream).await;
                    });
                }
            });
            Self {
                endpoint,
                paused,
                drop_host: Some(drop_host),
                task,
            }
        }

        fn pause_and_drop_host(&mut self) {
            self.paused.send_replace(true);
            self.drop_host.take().unwrap().send(()).unwrap();
        }

        fn resume(&self) {
            self.paused.send_replace(false);
        }
    }

    impl Drop for TestDisconnectProxy {
        fn drop(&mut self) {
            self.task.abort();
        }
    }

    struct CaptureWriter {
        bytes: Arc<Mutex<Vec<u8>>>,
    }

    impl Write for CaptureWriter {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.bytes.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn test_attachment_target() -> HostAttachmentTarget {
        HostAttachmentTarget {
            dock_target: DockTarget::Local,
            local_cwd: std::env::temp_dir(),
        }
    }

    fn test_session_metadata() -> LiveShareSessionMetadata {
        LiveShareSessionMetadata {
            project_path: "/git/muxdock".to_owned(),
            host_label: "developer@nova".to_owned(),
            target_kind: TargetKind::Ssh,
            model: Some("claude-opus-4-8".to_owned()),
            effort: Some("high".to_owned()),
            git: Some(GitInfo {
                branch: "main".to_owned(),
                dirty: true,
                changed: 2,
                staged: 1,
                insertions: 12,
                deletions: 4,
                ahead: 1,
                behind: 0,
                worktree: None,
            }),
            usage: Some(SessionUsage {
                used_tokens: 42_000,
                limit_tokens: 200_000,
            }),
            subscription: Some(Box::new(SubscriptionUsage {
                five_hour_pct: Some(23.5),
                week_pct: Some(61.0),
                five_hour_resets_at: Some(1_800_000_000),
                week_resets_at: Some(1_800_500_000),
            })),
        }
    }

    fn fixed_live_share_invite(endpoint: &str, policy: BrokerUrlPolicy) -> String {
        Invite::new(
            Url::parse(endpoint).unwrap(),
            SessionId::from_bytes([0x31; 16]),
            JoinToken::from_bytes([0x32; 32]),
            RoomKey::from_bytes([0x33; 32]),
            Some("Browser carrier test".to_owned()),
            policy,
        )
        .unwrap()
        .to_invite_string()
        .expose_secret()
        .to_owned()
    }

    fn browser_live_remote_carrier(invite: &str) -> String {
        let mut fragment = url::form_urlencoded::Serializer::new(String::new());
        fragment.append_pair("invite", invite);
        format!("https://{BROWSER_LIVE_REMOTE_HOST}/#{}", fragment.finish())
    }

    #[test]
    fn canonical_invite_accepts_raw_and_official_browser_carrier() {
        let invite =
            fixed_live_share_invite("wss://broker.example.com/ws", BrokerUrlPolicy::Production);
        let carrier = browser_live_remote_carrier(&invite);
        let before_fragment = carrier.split('#').next().unwrap();

        assert_eq!(
            canonical_live_share_invite_text(BrokerUrlPolicy::Production, &invite).unwrap(),
            invite
        );
        assert_eq!(
            canonical_live_share_invite_text(BrokerUrlPolicy::Production, &carrier).unwrap(),
            invite
        );
        assert_eq!(before_fragment, "https://share.muxdock.com/");
        assert!(!before_fragment.contains("muxdock://"));
        assert!(!before_fragment.contains("token"));
    }

    #[test]
    fn clipboard_text_wraps_public_invites_for_browser_live_remote() {
        let invite_text =
            fixed_live_share_invite("wss://broker.example.com/ws", BrokerUrlPolicy::Production);
        let invite = Invite::parse_with_policy(&invite_text, BrokerUrlPolicy::Production).unwrap();
        let copied = clipboard_live_share_text(&invite);

        assert_eq!(copied, browser_live_remote_carrier(&invite_text));
        assert_eq!(
            canonical_live_share_invite_text(BrokerUrlPolicy::Production, &copied).unwrap(),
            invite_text
        );
    }

    #[test]
    fn clipboard_text_keeps_loopback_development_invites_raw() {
        let invite_text = fixed_live_share_invite(
            "ws://127.0.0.1:8787/ws",
            BrokerUrlPolicy::LoopbackDevelopment,
        );
        let invite =
            Invite::parse_with_policy(&invite_text, BrokerUrlPolicy::LoopbackDevelopment).unwrap();

        assert_eq!(clipboard_live_share_text(&invite), invite_text);
    }

    #[test]
    fn relay_clipboard_text_is_the_browser_link_it_joined_with() {
        let invite = test_relay_invite();
        assert_eq!(
            JoinShareController::detached_for_test().clipboard_text(),
            browser_live_remote_carrier(invite.to_invite_string().expose_secret())
        );
    }

    #[test]
    fn browser_carrier_rejects_lookalike_query_and_extra_fragment_fields() {
        let invite =
            fixed_live_share_invite("wss://broker.example.com/ws", BrokerUrlPolicy::Production);
        let carrier = browser_live_remote_carrier(&invite);
        let encoded_fragment = carrier.split_once('#').unwrap().1;
        let invalid = [
            carrier.replace("share.muxdock.com", "share.muxdock.com.attacker.example"),
            format!("https://share.muxdock.com/?{encoded_fragment}"),
            format!("{carrier}&extra=1"),
            format!("{carrier}&invite=duplicate"),
            format!("https://share.muxdock.com/other#{encoded_fragment}"),
        ];

        for candidate in invalid {
            assert!(
                canonical_live_share_invite_text(BrokerUrlPolicy::Production, &candidate).is_err()
            );
        }
    }

    #[test]
    fn browser_carrier_never_wraps_loopback_development_invites() {
        let invite = fixed_live_share_invite(
            "ws://127.0.0.1:8787/ws",
            BrokerUrlPolicy::LoopbackDevelopment,
        );
        let carrier = browser_live_remote_carrier(&invite);

        assert_eq!(
            canonical_live_share_invite_text(BrokerUrlPolicy::LoopbackDevelopment, &invite)
                .unwrap(),
            invite
        );
        assert!(
            canonical_live_share_invite_text(BrokerUrlPolicy::LoopbackDevelopment, &carrier)
                .is_err()
        );
    }

    #[test]
    fn browser_carrier_errors_do_not_echo_bearer_input() {
        let bearer = "secret-bearing-browser-value";
        let carrier =
            format!("https://share.muxdock.com/#invite=muxdock%3A%2F%2Fjoin%3Ftoken%3D{bearer}");
        let error =
            canonical_live_share_invite_text(BrokerUrlPolicy::Production, &carrier).unwrap_err();

        assert!(!error.contains(bearer));
    }

    #[test]
    fn join_input_writer_rejects_input_after_relay_ends() {
        let (sender, mut receiver) = mpsc::channel(1);
        let (command, _command_receiver) = mpsc::channel(1);
        let status = Arc::new(Mutex::new(JoinShareStatus {
            phase: JoinSharePhase::Active,
            attachment: None,
            last_attachment_error: None,
            attachment_settled_at: None,
            file_fetch: None,
            metadata: LiveShareSessionMetadata::default(),
        }));
        set_join_ended(&status, "host disconnected".to_owned());
        let mut writer = JoinInputWriter {
            sender,
            command,
            status,
        };

        let error = writer.write(b"ignored").unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
        assert!(matches!(
            receiver.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        ));
    }

    #[test]
    fn joiner_rejects_terminal_sequence_gap_before_mutating_screen() {
        let sid = SessionId::from_bytes([0x61; 16]);
        let client_id = ClientId::from_bytes([0x62; 16]);
        let room_key = RoomKey::from_bytes([0x63; 32]);
        let screen = Arc::new(Mutex::new(ScreenBuffer::new(ScreenSize {
            cols: 12,
            rows: 3,
        })));
        let terminal = TerminalRuntime::new(screen);
        let context = JoinRunContext {
            file_staging_root: None,
            sid,
            client_id,
            attachment_credit_chunks: 8,
            broker: Url::parse("ws://127.0.0.1:8787/ws").unwrap(),
            token: JoinToken::from_bytes([3; 32]),
            room_key: room_key.clone(),
            terminal: Arc::clone(&terminal),
            status: Arc::new(Mutex::new(JoinShareStatus {
                phase: JoinSharePhase::Active,
                attachment: None,
                last_attachment_error: None,
                attachment_settled_at: None,
                file_fetch: None,
                metadata: LiveShareSessionMetadata::default(),
            })),
        };
        let terminal_seq = TerminalSeq::new(7);
        let encoded = OutputEncoderV1::new()
            .encode(b"must-not-apply", false)
            .unwrap();
        let plaintext_len = u32::try_from(encoded.bytes.len()).unwrap();
        let payload = SealedPayloadV1::HostOutput {
            terminal_seq,
            reset: encoded.reset,
            decoded_len: encoded.decoded_len,
            bytes: encoded.bytes,
        };
        let envelope = sealed::seal(
            &room_key,
            sid,
            SenderId::Host,
            1,
            RouteMetadataV1::HostOutput {
                terminal_seq,
                plaintext_len,
            },
            &payload,
        )
        .unwrap();
        let frame = sealed::encode(&envelope).unwrap();
        let mut inbound_sequences = SequenceTracker::default();
        let mut terminal_stream = ActiveTerminalStream::from_snapshot_boundary(
            SnapshotBoundary::new(TerminalSeq::new(5)),
        );

        let mut output_decoder = OutputDecoderV1::awaiting_reset();
        let error = handle_joiner_binary(
            &frame,
            &mut inbound_sequences,
            &mut terminal_stream,
            &mut output_decoder,
            &context,
        )
        .unwrap_err();

        assert!(error.contains("terminal stream is out of order"));
        assert_eq!(terminal_stream.last_terminal_seq(), TerminalSeq::new(5));
        assert_eq!(terminal.screen().lock().unwrap().cell(0, 0).ch, ' ');
    }

    async fn receive_test_message(socket: &mut HostSocket) -> Message {
        loop {
            let message = timeout(TEST_TIMEOUT, socket.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            if let Message::Ping(payload) = message {
                socket.send(Message::Pong(payload)).await.unwrap();
                continue;
            }
            return message;
        }
    }

    async fn receive_test_control(socket: &mut HostSocket) -> ControlFrameV1 {
        match receive_test_message(socket).await {
            Message::Text(text) => decode_control(text.as_bytes()).unwrap(),
            other => panic!("expected control frame, got {other:?}"),
        }
    }

    async fn send_test_control(socket: &mut HostSocket, frame: &ControlFrameV1) {
        let encoded = encode_control(frame).unwrap();
        socket.send(Message::Text(encoded.into())).await.unwrap();
    }

    async fn join_with_invite(broker: &TestBroker, invite: &Invite) -> (HostSocket, ClientId) {
        let mut joiner = broker.connect().await;
        send_test_control(
            &mut joiner,
            &ControlFrameV1::Join {
                protocol_version: SHARE_PROTOCOL_VERSION,
                sid: invite.session_id(),
                token: invite.join_token().clone(),
            },
        )
        .await;
        let ControlFrameV1::JoinOk {
            sid,
            client_id,
            attachment_credit_chunks: _,
        } = receive_test_control(&mut joiner).await
        else {
            panic!("expected join_ok");
        };
        assert_eq!(sid, invite.session_id());
        (joiner, client_id)
    }

    async fn receive_host_bootstrap(
        socket: &mut HostSocket,
        sid: SessionId,
        client_id: ClientId,
        room_key: &RoomKey,
        tracker: &mut SequenceTracker,
    ) -> (SnapshotId, TerminalSeq) {
        let mut descriptor = None;
        let mut begin_id = None;
        let mut base_terminal_seq = None;
        let mut chunks = Vec::new();
        let mut saw_session_info = false;
        let mut saw_bootstrapping_presence = false;

        loop {
            match receive_test_message(socket).await {
                Message::Text(text) => {
                    let frame = decode_control(text.as_bytes()).unwrap();
                    if let ControlFrameV1::PresenceChanged {
                        sid: presence_sid,
                        clients,
                    } = frame
                    {
                        assert_eq!(presence_sid, sid);
                        saw_bootstrapping_presence = clients.iter().any(|client| {
                            client.client_id == client_id
                                && client.phase == JoinerPhase::Bootstrapping
                        });
                    }
                }
                Message::Binary(frame) => {
                    let envelope = sealed::decode(&frame).unwrap();
                    let payload = sealed::open(
                        room_key,
                        sid,
                        Recipient::Joiner(client_id),
                        tracker,
                        &envelope,
                    )
                    .unwrap();
                    match payload {
                        SealedPayloadV1::SessionInfo {
                            title,
                            tool,
                            metadata,
                        } => {
                            assert_eq!(title, "Shared SSH session");
                            assert_eq!(tool, "Claude Code");
                            assert_eq!(*metadata, metadata_to_wire(test_session_metadata()));
                            saw_session_info = true;
                        }
                        SealedPayloadV1::TerminalSnapshotBegin {
                            snapshot_id,
                            base_terminal_seq: base,
                            format_version,
                            compressed_size,
                            decoded_size,
                            sha256,
                        } => {
                            begin_id = Some(snapshot_id);
                            base_terminal_seq = Some(base);
                            descriptor = Some(SnapshotDescriptorV1 {
                                format_version,
                                compressed_size,
                                decoded_size,
                                sha256,
                            });
                        }
                        SealedPayloadV1::TerminalSnapshotChunk {
                            snapshot_id,
                            chunk_index,
                            bytes,
                        } => {
                            assert_eq!(Some(snapshot_id), begin_id);
                            chunks.push((chunk_index, bytes));
                        }
                        SealedPayloadV1::TerminalSnapshotFinish {
                            snapshot_id,
                            total_chunks,
                        } => {
                            assert_eq!(Some(snapshot_id), begin_id);
                            let descriptor = descriptor.unwrap();
                            let mut reassembler =
                                SnapshotReassemblerV1::new(descriptor, total_chunks).unwrap();
                            for (chunk_index, bytes) in &chunks {
                                reassembler.push(*chunk_index, bytes).unwrap();
                            }
                            let compressed = reassembler.finish().unwrap();
                            let snapshot = decode_snapshot(&compressed, descriptor).unwrap();
                            let base = base_terminal_seq.unwrap();
                            assert_eq!(snapshot.base_terminal_seq, base);
                            let primary_text: String = snapshot
                                .screen
                                .primary
                                .cells
                                .iter()
                                .map(|cell| cell.ch)
                                .collect();
                            assert!(primary_text.contains("host-ready"));
                            assert!(saw_session_info);
                            assert!(saw_bootstrapping_presence);
                            return (snapshot_id, base);
                        }
                        other => panic!("unexpected payload while receiving bootstrap: {other:?}"),
                    }
                }
                other => panic!("unexpected WebSocket message during bootstrap: {other:?}"),
            }
        }
    }

    async fn send_joiner_payload(
        socket: &mut HostSocket,
        room_key: &RoomKey,
        sid: SessionId,
        client_id: ClientId,
        route_seq: u64,
        metadata: RouteMetadataV1,
        payload: &SealedPayloadV1,
    ) {
        let envelope = sealed::seal(
            room_key,
            sid,
            SenderId::Joiner(client_id),
            route_seq,
            metadata,
            payload,
        )
        .unwrap();
        let frame = sealed::encode(&envelope).unwrap();
        socket.send(Message::Binary(frame.into())).await.unwrap();
    }

    async fn receive_host_payload(
        socket: &mut HostSocket,
        room_key: &RoomKey,
        sid: SessionId,
        client_id: ClientId,
        tracker: &mut SequenceTracker,
    ) -> SealedPayloadV1 {
        loop {
            match receive_test_message(socket).await {
                Message::Binary(frame) => {
                    let envelope = sealed::decode(&frame).unwrap();
                    return sealed::open(
                        room_key,
                        sid,
                        Recipient::Joiner(client_id),
                        tracker,
                        &envelope,
                    )
                    .unwrap();
                }
                Message::Text(_) => {}
                other => panic!("unexpected WebSocket message: {other:?}"),
            }
        }
    }

    async fn wait_for_active_viewer(controller: &HostShareController) {
        timeout(TEST_TIMEOUT, async {
            loop {
                let display = controller.display();
                if display.viewer_count == 1 && display.active_viewer_count == 1 {
                    return;
                }
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
    }

    fn terminal_visible_text(terminal: &Arc<TerminalRuntime>) -> String {
        let screen = terminal.screen();
        let screen = screen.lock().unwrap();
        let size = screen.size();
        let mut text = String::new();
        for row in 0..size.rows {
            for col in 0..size.cols {
                text.push(screen.cell(row, col).ch);
            }
        }
        text
    }

    async fn wait_for_rotated_invite(controller: &HostShareController, previous: &str) -> String {
        timeout(TEST_TIMEOUT, async {
            loop {
                let invite = controller.invite_text().unwrap();
                if invite != previous {
                    return invite;
                }
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap()
    }

    #[test]
    fn settings_require_wss_unless_loopback_is_explicit() {
        let mut settings = Settings {
            live_share_broker_url: Some("ws://127.0.0.1:8787/ws".to_owned()),
            ..Settings::default()
        };
        assert!(HostShareConfig::from_settings(&settings).is_err());
        settings.live_share_transport_policy = LiveShareTransportPolicy::AllowInsecureLoopback;
        assert!(HostShareConfig::from_settings(&settings).unwrap().is_some());
        settings.live_share_broker_url = Some("ws://example.com/ws".to_owned());
        assert!(HostShareConfig::from_settings(&settings).is_err());
    }

    #[test]
    fn one_off_server_uses_the_same_transport_policy() {
        let secure = HostShareConfig::from_endpoint(
            "  wss://broker.example.com/ws  ",
            BrokerUrlPolicy::Production,
        )
        .unwrap();
        assert_eq!(secure.endpoint(), "wss://broker.example.com/ws");
        assert!(
            HostShareConfig::from_endpoint("ws://127.0.0.1:8787/ws", BrokerUrlPolicy::Production)
                .is_err()
        );
        assert!(
            HostShareConfig::from_endpoint(
                "ws://127.0.0.1:8787/ws",
                BrokerUrlPolicy::LoopbackDevelopment
            )
            .is_ok()
        );
    }

    #[test]
    fn invite_label_truncates_only_at_utf8_boundaries() {
        let label = format!("{}suffix", "中".repeat(50));
        let bounded = bounded_label(&label).unwrap();
        assert!(bounded.len() <= INVITE_LABEL_MAX_BYTES);
        assert!(label.starts_with(&bounded));
    }

    #[test]
    fn attachment_names_are_reduced_to_safe_basenames() {
        assert_eq!(sanitize_attachment_name(r"..\nested/shot.png"), "shot.png");
        assert_eq!(sanitize_attachment_name("CON.txt"), "_CON.txt");
        assert_eq!(sanitize_attachment_name("bad<>:\0name. "), "bad____name");
        let long = sanitize_attachment_name(&"中".repeat(100));
        assert!(long.len() <= ATTACHMENT_NAME_MAX_BYTES);
        assert!(long.is_char_boundary(long.len()));
    }

    #[test]
    fn repeated_attachment_basenames_get_distinct_staging_names() {
        let first = unique_attachment_name("report.pdf", TransferId::from_bytes([1; 16]));
        let second = unique_attachment_name("report.pdf", TransferId::from_bytes([2; 16]));
        assert_ne!(first, second);
        assert_eq!(
            Path::new(&first).extension().and_then(|ext| ext.to_str()),
            Some("pdf")
        );
        assert_eq!(
            Path::new(&second).extension().and_then(|ext| ext.to_str()),
            Some("pdf")
        );
    }

    #[test]
    fn attachment_size_limit_is_inclusive() {
        assert!(validate_attachment_size(usize::try_from(ATTACHMENT_MAX_BYTES).unwrap()).is_ok());
        assert!(
            validate_attachment_size(
                usize::try_from(ATTACHMENT_MAX_BYTES)
                    .unwrap()
                    .saturating_add(1)
            )
            .is_err()
        );
    }

    #[test]
    fn attachment_preparation_rejects_files_outside_the_remaining_batch_budget() {
        let fixture = tempfile::tempdir().unwrap();
        let path = fixture.path().join("video.mp4");
        fs::write(&path, b"video").unwrap();
        assert_eq!(prepare_path_attachment(&path, 5).unwrap().data, b"video");
        assert!(
            prepare_path_attachment(&path, 4)
                .unwrap_err()
                .contains("200 MiB queue")
        );
        assert!(validate_attachment_preparation_size(100 * 1024 * 1024, 100 * 1024 * 1024).is_ok());
        assert!(
            validate_attachment_preparation_size(
                100 * 1024 * 1024 + 1,
                JOINER_ATTACHMENT_QUEUE_MAX_BYTES
            )
            .unwrap_err()
            .contains("100 MiB limit")
        );
        fs::File::create(&path)
            .unwrap()
            .set_len(ATTACHMENT_MAX_BYTES + 1)
            .unwrap();
        assert!(
            prepare_path_attachment(&path, JOINER_ATTACHMENT_QUEUE_MAX_BYTES)
                .unwrap_err()
                .contains("100 MiB limit")
        );
    }

    #[test]
    fn reconnect_backoff_caps_at_fifteen_seconds() {
        let mut delay = Duration::ZERO;
        let mut observed = Vec::new();
        for _ in 0..7 {
            delay = next_reconnect_delay(delay);
            observed.push(delay);
        }
        assert_eq!(observed, [1, 2, 4, 8, 15, 15, 15].map(Duration::from_secs));
    }

    #[test]
    fn reconnect_status_transitions_clear_transfers_and_recover() {
        let attachment = LiveShareAttachmentDisplay {
            name: "queued.txt".to_owned(),
            phase: LiveShareAttachmentPhase::Queued,
            completed_bytes: 0,
            total_bytes: 10,
        };
        let host_status = Arc::new(Mutex::new(HostShareStatus {
            invite: None,
            viewer_count: 2,
            active_viewer_count: 1,
            phase: HostSharePhase::Active,
            attachment: Some(attachment.clone()),
            last_attachment_error: None,
            attachment_settled_at: None,
            file_fetch: None,
        }));
        set_host_reconnecting(&host_status, 3, "network unavailable".to_owned());
        let display = host_status.lock().unwrap().display();
        assert_eq!(display.viewer_count, 0);
        assert_eq!(display.active_viewer_count, 0);
        assert_eq!(display.attachment, None);
        assert!(matches!(
            display.phase,
            HostSharePhase::Reconnecting { attempt: 3, reason }
                if reason == "network unavailable"
        ));
        set_host_active(&host_status);
        assert_eq!(host_status.lock().unwrap().phase, HostSharePhase::Active);

        let join_status = Arc::new(Mutex::new(JoinShareStatus {
            phase: JoinSharePhase::Active,
            attachment: Some(attachment),
            last_attachment_error: None,
            attachment_settled_at: None,
            file_fetch: None,
            metadata: LiveShareSessionMetadata::default(),
        }));
        set_join_reconnecting(&join_status, 2, "host unavailable".to_owned());
        let display = join_status.lock().unwrap().display();
        assert_eq!(display.attachment, None);
        assert!(matches!(
            display.phase,
            JoinSharePhase::Reconnecting { attempt: 2, reason }
                if reason == "host unavailable"
        ));
        set_join_active(&join_status);
        assert_eq!(join_status.lock().unwrap().phase, JoinSharePhase::Active);
    }

    /// 2026-12-01: a failed upload card stayed in the pane until the next
    /// upload. A settled card now goes after a few seconds; one in progress
    /// stays (ADR-0259).
    #[test]
    fn a_settled_attachment_card_goes_after_a_few_seconds() {
        let failed = LiveShareAttachmentDisplay {
            name: "shot.png".to_owned(),
            phase: LiveShareAttachmentPhase::Failed("attachment transfer timed out".to_owned()),
            completed_bytes: 20,
            total_bytes: 20,
        };
        let settled = std::time::Instant::now();
        let shown_after = |seconds: u64| {
            shown_attachment(
                Some(&failed),
                Some(settled),
                settled + Duration::from_secs(seconds),
            )
        };
        assert_eq!(shown_after(1), Some(failed.clone()));
        assert_eq!(shown_after(SETTLED_ATTACHMENT_SHOWN_FOR.as_secs()), None);
        let sending = LiveShareAttachmentDisplay {
            phase: LiveShareAttachmentPhase::Sending,
            ..failed.clone()
        };
        assert_eq!(
            shown_attachment(Some(&sending), None, settled + Duration::from_hours(1)),
            Some(sending.clone())
        );

        let status = Arc::new(Mutex::new(JoinShareStatus {
            phase: JoinSharePhase::Active,
            attachment: None,
            last_attachment_error: None,
            attachment_settled_at: None,
            file_fetch: None,
            metadata: LiveShareSessionMetadata::default(),
        }));
        set_join_attachment(&status, Some(failed));
        assert!(status.lock().unwrap().attachment_settled_at.is_some());
        set_join_attachment(&status, Some(sending.clone()));
        assert!(status.lock().unwrap().attachment_settled_at.is_none());
        assert_eq!(status.lock().unwrap().display().attachment, Some(sending));
    }

    /// The relay gave up while the host, which had every byte, was still
    /// filing the file. Saying "timed out" then is wrong: the path was typed
    /// a moment later (ADR-0259).
    #[test]
    fn a_timeout_after_the_last_byte_says_the_file_may_still_arrive() {
        assert_eq!(
            join_attachment_failure_message(AttachmentAbortReason::Timeout, true),
            UNCONFIRMED_ATTACHMENT_MESSAGE
        );
        assert_eq!(
            join_attachment_failure_message(AttachmentAbortReason::Timeout, false),
            "attachment transfer timed out"
        );
        assert_eq!(
            join_attachment_failure_message(AttachmentAbortReason::IntegrityMismatch, true),
            attachment_abort_message(AttachmentAbortReason::IntegrityMismatch)
        );
    }

    #[test]
    fn newest_transfer_kind_replaces_stale_tab_status() {
        let completed_fetch = LiveShareFileFetchDisplay {
            name: "old-report.md".to_owned(),
            phase: LiveShareFileFetchPhase::Completed,
            completed_bytes: 10,
            total_bytes: 10,
        };
        let sending_attachment = LiveShareAttachmentDisplay {
            name: "new-image.png".to_owned(),
            phase: LiveShareAttachmentPhase::Sending,
            completed_bytes: 2,
            total_bytes: 20,
        };

        let join_status = Arc::new(Mutex::new(JoinShareStatus {
            phase: JoinSharePhase::Active,
            attachment: None,
            last_attachment_error: None,
            attachment_settled_at: None,
            file_fetch: Some(completed_fetch.clone()),
            metadata: LiveShareSessionMetadata::default(),
        }));
        set_join_attachment(&join_status, Some(sending_attachment.clone()));
        let join_display = join_status.lock().unwrap().display();
        assert_eq!(join_display.attachment, Some(sending_attachment.clone()));
        assert_eq!(join_display.file_fetch, None);
        set_join_attachment(
            &join_status,
            Some(LiveShareAttachmentDisplay {
                name: "broken.bin".into(),
                phase: LiveShareAttachmentPhase::Failed("host rejected".into()),
                completed_bytes: 1,
                total_bytes: 2,
            }),
        );
        set_join_attachment(&join_status, Some(sending_attachment.clone()));
        assert_eq!(
            join_status.lock().unwrap().display().last_attachment_error,
            Some("broken.bin: host rejected".into())
        );
        set_join_file_fetch(&join_status, Some(completed_fetch.clone()));
        let join_display = join_status.lock().unwrap().display();
        assert_eq!(join_display.attachment, None);
        assert_eq!(join_display.file_fetch, Some(completed_fetch.clone()));

        let host_status = Arc::new(Mutex::new(HostShareStatus {
            invite: None,
            viewer_count: 1,
            active_viewer_count: 1,
            phase: HostSharePhase::Active,
            attachment: None,
            last_attachment_error: None,
            attachment_settled_at: None,
            file_fetch: Some(completed_fetch.clone()),
        }));
        set_host_attachment(&host_status, Some(sending_attachment.clone()));
        let host_display = host_status.lock().unwrap().display();
        assert_eq!(host_display.attachment, Some(sending_attachment));
        assert_eq!(host_display.file_fetch, None);
        set_host_file_fetch(&host_status, Some(completed_fetch.clone()));
        let host_display = host_status.lock().unwrap().display();
        assert_eq!(host_display.attachment, None);
        assert_eq!(host_display.file_fetch, Some(completed_fetch));
    }

    #[test]
    fn downloaded_file_stages_atomically_and_cancelled_handoff_cleans_final() {
        let sid = SessionId::from_bytes([0x31; 16]);
        let transfer_id = TransferId::from_bytes([0x32; 16]);
        let root = std::env::temp_dir().join(format!(
            "muxdock-live-share-stage-{}",
            TransferId::generate().unwrap()
        ));
        let fetched = stage_live_share_file_at(
            &root,
            sid,
            transfer_id,
            "../safe-report.md",
            b"verified contents",
        )
        .unwrap();
        assert_eq!(fetched.display_name, "safe-report.md");
        assert_eq!(fs::read(&fetched.local_path).unwrap(), b"verified contents");
        assert!(
            !fetched
                .local_path
                .parent()
                .unwrap()
                .join(".download.part")
                .exists()
        );

        let budget = Arc::new(Mutex::new(AttachmentQueueBudget {
            file_fetch_active: true,
            ..AttachmentQueueBudget::default()
        }));
        let (completion, receiver) = oneshot::channel();
        drop(receiver);
        QueuedFileFetch {
            token: Token {
                kind: TokenKind::Relative,
                text: "safe-report.md".to_owned(),
                line: None,
            },
            completion: Some(completion),
            _reservation: FileFetchQueueReservation {
                budget: Arc::clone(&budget),
            },
        }
        .complete(Ok(fetched.clone()));
        assert!(!fetched.local_path.exists());
        assert!(!budget.lock().unwrap().file_fetch_active);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn stale_stage_completion_cleans_file_without_replacing_new_fetch() {
        let sid = SessionId::from_bytes([0x35; 16]);
        let stale_transfer_id = TransferId::from_bytes([0x36; 16]);
        let current_transfer_id = TransferId::from_bytes([0x37; 16]);
        let root = std::env::temp_dir().join(format!(
            "muxdock-live-share-stale-stage-{}",
            TransferId::generate().unwrap()
        ));
        let fetched = stage_live_share_file_at(
            &root,
            sid,
            stale_transfer_id,
            "old-report.md",
            b"stale contents",
        )
        .unwrap();

        let budget = Arc::new(Mutex::new(AttachmentQueueBudget {
            file_fetch_active: true,
            ..AttachmentQueueBudget::default()
        }));
        let (completion, _receiver) = oneshot::channel();
        let mut file_fetch = Some(IncomingFileFetch {
            transfer_id: current_transfer_id,
            queued: QueuedFileFetch {
                token: Token {
                    kind: TokenKind::Filename,
                    text: "new-report.md".to_owned(),
                    line: None,
                },
                completion: Some(completion),
                _reservation: FileFetchQueueReservation {
                    budget: Arc::clone(&budget),
                },
            },
            state: IncomingFileFetchState::WaitingForHost,
        });
        let completion = JoinFileStageCompletion {
            transfer_id: stale_transfer_id,
            result: Ok(fetched.clone()),
        };

        assert!(
            take_current_join_file_stage(&mut file_fetch, &completion)
                .unwrap()
                .is_none(),
            "a late worker completion is benign"
        );
        assert!(!fetched.local_path.exists());
        assert_eq!(
            file_fetch.as_ref().map(|fetch| fetch.transfer_id),
            Some(current_transfer_id),
            "the newer in-flight fetch must remain installed"
        );
        assert!(budget.lock().unwrap().file_fetch_active);

        drop(file_fetch);
        assert!(!budget.lock().unwrap().file_fetch_active);
        fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn disconnect_completes_pending_file_fetch_with_error() {
        let budget = Arc::new(Mutex::new(AttachmentQueueBudget {
            file_fetch_active: true,
            ..AttachmentQueueBudget::default()
        }));
        let (completion, receiver) = oneshot::channel();
        let mut file_fetch = Some(IncomingFileFetch {
            transfer_id: TransferId::from_bytes([0x41; 16]),
            queued: QueuedFileFetch {
                token: Token {
                    kind: TokenKind::Filename,
                    text: "notes.md".to_owned(),
                    line: None,
                },
                completion: Some(completion),
                _reservation: FileFetchQueueReservation {
                    budget: Arc::clone(&budget),
                },
            },
            state: IncomingFileFetchState::WaitingForHost,
        });
        let status = Arc::new(Mutex::new(JoinShareStatus {
            phase: JoinSharePhase::Active,
            attachment: None,
            last_attachment_error: None,
            attachment_settled_at: None,
            file_fetch: None,
            metadata: LiveShareSessionMetadata::default(),
        }));

        fail_join_file_fetch(
            &mut file_fetch,
            "Live Share host disconnected".to_owned(),
            &status,
        );

        assert_eq!(
            receiver.await.unwrap().unwrap_err(),
            "Live Share host disconnected"
        );
        assert!(!budget.lock().unwrap().file_fetch_active);
        assert!(matches!(
            status.lock().unwrap().file_fetch,
            Some(LiveShareFileFetchDisplay {
                phase: LiveShareFileFetchPhase::Failed(_),
                ..
            })
        ));
    }

    #[test]
    fn host_file_prepare_accepts_safe_regular_file_and_rejects_unsafe_type() {
        let root = std::env::temp_dir().join(format!(
            "muxdock-live-share-source-{}",
            TransferId::generate().unwrap()
        ));
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("notes.md"), b"host contents").unwrap();
        fs::write(root.join("tool.exe"), b"not openable").unwrap();
        let target = HostAttachmentTarget {
            dock_target: DockTarget::Local,
            local_cwd: root.clone(),
        };
        let prepared = prepare_host_file_fetch(
            SessionId::from_bytes([0x51; 16]),
            ClientId::from_bytes([0x52; 16]),
            TransferId::from_bytes([0x53; 16]),
            FileFetchKindV1::Filename,
            "notes.md",
            &target,
        )
        .unwrap();
        assert_eq!(prepared.display_name, "notes.md");
        assert_eq!(prepared.data, b"host contents");
        let failure = prepare_host_file_fetch(
            SessionId::from_bytes([0x54; 16]),
            ClientId::from_bytes([0x55; 16]),
            TransferId::from_bytes([0x56; 16]),
            FileFetchKindV1::Filename,
            "tool.exe",
            &target,
        )
        .unwrap_err();
        assert_eq!(failure.reason, AttachmentAbortReason::UnsafeType);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn attachment_queue_bounds_zero_byte_items_by_count() {
        let (command, mut receiver) = mpsc::channel(JOINER_COMMAND_QUEUE_FRAMES);
        let attachment_budget = Arc::new(Mutex::new(AttachmentQueueBudget::default()));
        let controller = JoinShareController {
            inner: Arc::new(JoinShareControllerInner {
                sid: SessionId::from_bytes([0; 16]),
                invite: test_relay_invite(),
                command,
                transcripts: JoinTranscriptQueue::new().0,
                status: Arc::new(Mutex::new(JoinShareStatus {
                    phase: JoinSharePhase::Active,
                    attachment: None,
                    last_attachment_error: None,
                    attachment_settled_at: None,
                    file_fetch: None,
                    metadata: LiveShareSessionMetadata::default(),
                })),
                attachment_budget,
            }),
        };
        let batch = |prefix: &str| {
            (0..JOINER_ATTACHMENT_BATCH_MAX)
                .map(|index| LiveShareAttachment {
                    kind: AttachmentKindV1::File,
                    display_name: format!("{prefix}-{index}.txt"),
                    mime: None,
                    data: Vec::new(),
                })
                .collect()
        };

        controller.send_attachments(batch("first")).unwrap();
        let first = receiver.try_recv().unwrap();
        controller.send_attachments(batch("second")).unwrap();
        let second = receiver.try_recv().unwrap();
        assert!(
            controller
                .send_attachments(vec![LiveShareAttachment {
                    kind: AttachmentKindV1::File,
                    display_name: "overflow.txt".to_owned(),
                    mime: None,
                    data: Vec::new(),
                }])
                .is_err()
        );

        drop(first);
        controller
            .send_attachments(vec![LiveShareAttachment {
                kind: AttachmentKindV1::File,
                display_name: "after-release.txt".to_owned(),
                mime: None,
                data: Vec::new(),
            }])
            .unwrap();
        drop(second);
    }

    #[test]
    fn reconnect_preserves_unstarted_pending_uploads_without_replaying_current() {
        let budget = Arc::new(Mutex::new(AttachmentQueueBudget::default()));
        let reservation = |bytes| AttachmentQueueReservation {
            bytes,
            budget: Arc::clone(&budget),
        };
        let queued = |name: &str, bytes: usize| QueuedAttachment {
            attachment: LiveShareAttachment {
                kind: AttachmentKindV1::File,
                display_name: name.to_owned(),
                mime: None,
                data: vec![0; bytes],
            },
            _reservation: reservation(bytes),
        };
        let current = queued("current.txt", 1);
        let pending = queued("pending.txt", 2);
        let runtime = JoinAttachmentRuntime {
            current: Some(OutgoingAttachment::new(current).unwrap()),
            pending: VecDeque::from([pending]),
        };

        let retry = runtime.into_reconnect_pending();
        assert_eq!(
            retry
                .iter()
                .map(|item| item.attachment.display_name.as_str())
                .collect::<Vec<_>>(),
            ["pending.txt"]
        );
    }

    #[test]
    fn attachment_reference_is_injected_as_one_paste_for_the_host_modes() {
        let terminal = TerminalRuntime::new(Arc::new(Mutex::new(ScreenBuffer::new(ScreenSize {
            cols: 20,
            rows: 4,
        }))));
        assert_eq!(
            attachment_reference_bytes(" @shot.png ", &terminal),
            b" @shot.png ".to_vec(),
            "no paste mode: plain bytes"
        );

        terminal.feed_output(b"\x1b[?2004h");
        assert_eq!(
            attachment_reference_bytes(" @shot.png ", &terminal),
            b"\x1b[200~ @shot.png \x1b[201~".to_vec()
        );
    }

    #[tokio::test]
    async fn availability_probe_is_side_effect_free_and_tracks_invite_lifecycle() {
        let broker = TestBroker::start().await;
        let terminal = TerminalRuntime::new(Arc::new(Mutex::new(ScreenBuffer::new(ScreenSize {
            cols: 20,
            rows: 4,
        }))));
        let writer: Arc<Mutex<Box<dyn Write + Send>>> =
            Arc::new(Mutex::new(Box::new(CaptureWriter {
                bytes: Arc::new(Mutex::new(Vec::new())),
            })));
        let host = start_host_share(
            HostShareConfig::loopback(&broker.endpoint).unwrap(),
            terminal,
            writer,
            Arc::new(SessionActivity::default()),
            HostShareSessionInfo {
                title: "Probe target".to_owned(),
                tool: "Claude Code".to_owned(),
                metadata: test_session_metadata(),
            },
            test_attachment_target(),
            None,
        )
        .await
        .unwrap();

        let original = host.invite_text().unwrap();
        let parallel_results = futures_util::future::join_all(
            (0..8)
                .map(|_| probe_live_share(BrokerUrlPolicy::LoopbackDevelopment, original.clone())),
        )
        .await;
        assert!(
            parallel_results
                .iter()
                .all(|result| *result == LiveShareProbeResult::Available)
        );
        assert_eq!(host.display().viewer_count, 0);
        assert_eq!(host.display().active_viewer_count, 0);

        host.revoke_invite().unwrap();
        let rotated = wait_for_rotated_invite(&host, &original).await;
        assert_eq!(
            probe_live_share(BrokerUrlPolicy::LoopbackDevelopment, original).await,
            LiveShareProbeResult::Unavailable("Invite was revoked or replaced".to_owned())
        );
        assert_eq!(
            probe_live_share(BrokerUrlPolicy::LoopbackDevelopment, rotated.clone()).await,
            LiveShareProbeResult::Available
        );
        assert_eq!(host.display().viewer_count, 0);

        host.stop();
        drop(host);
        timeout(TEST_TIMEOUT, async {
            loop {
                if probe_live_share(BrokerUrlPolicy::LoopbackDevelopment, rotated.clone()).await
                    == LiveShareProbeResult::Unavailable("Room is no longer active".to_owned())
                {
                    return;
                }
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
    }

    #[test]
    fn probe_errors_distinguish_authoritative_and_transient_failures() {
        assert_eq!(
            probe_error_result(ProtocolErrorCode::UnknownRoom),
            LiveShareProbeResult::Unavailable("Room is no longer active".to_owned())
        );
        assert_eq!(
            probe_error_result(ProtocolErrorCode::TokenRevoked),
            LiveShareProbeResult::Unavailable("Invite was revoked or replaced".to_owned())
        );
        assert_eq!(
            probe_error_result(ProtocolErrorCode::InvalidMessage),
            LiveShareProbeResult::Unknown("Server does not support status checks".to_owned())
        );
        assert_eq!(
            probe_error_result(ProtocolErrorCode::RateLimited),
            LiveShareProbeResult::Unknown("Status check was rate limited".to_owned())
        );
    }

    #[test]
    fn host_resume_retries_while_the_previous_socket_is_still_active() {
        assert!(matches!(
            host_resume_protocol_failure(ProtocolErrorCode::InvalidRole),
            HostResumeFailure::Retry(_)
        ));
        assert!(matches!(
            host_resume_protocol_failure(ProtocolErrorCode::InvalidSequence),
            HostResumeFailure::End(_)
        ));
    }

    #[tokio::test]
    async fn resized_tui_state_bootstraps_without_timeout() {
        let broker = TestBroker::start().await;
        let screen = Arc::new(Mutex::new(ScreenBuffer::new(ScreenSize {
            cols: 10,
            rows: 5,
        })));
        screen.lock().unwrap().set_app_managed_screen(true);
        let terminal = TerminalRuntime::new(Arc::clone(&screen));
        terminal.feed_output(b"\x1b[5;10H\x1b7\x1b[1;9H");
        terminal.feed_output("中".as_bytes());
        assert!(terminal.resize_with(9, 2, || {}));

        let writer: Arc<Mutex<Box<dyn Write + Send>>> =
            Arc::new(Mutex::new(Box::new(CaptureWriter {
                bytes: Arc::new(Mutex::new(Vec::new())),
            })));
        let host = start_host_share(
            HostShareConfig::loopback(&broker.endpoint).unwrap(),
            terminal,
            writer,
            Arc::new(SessionActivity::default()),
            HostShareSessionInfo {
                title: "Resized TUI".to_owned(),
                tool: "Claude Code".to_owned(),
                metadata: test_session_metadata(),
            },
            test_attachment_target(),
            None,
        )
        .await
        .unwrap();

        let joined = timeout(
            TEST_TIMEOUT,
            join_live_share(
                BrokerUrlPolicy::LoopbackDevelopment,
                host.invite_text().unwrap(),
            ),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(joined.title, "Resized TUI");
    }

    #[tokio::test]
    async fn encrypted_viewer_input_cancels_staged_capacity_retry_before_forwarding() {
        let broker = TestBroker::start().await;
        let screen = Arc::new(Mutex::new(ScreenBuffer::new(ScreenSize {
            cols: 100,
            rows: 8,
        })));
        let terminal = TerminalRuntime::new(Arc::clone(&screen));
        terminal.feed_output(b"Selected model is at capacity.");
        let captured = Arc::new(Mutex::new(Vec::new()));
        let writer: Arc<Mutex<Box<dyn Write + Send>>> =
            Arc::new(Mutex::new(Box::new(CaptureWriter {
                bytes: Arc::clone(&captured),
            })));
        let activity = Arc::new(SessionActivity::default());
        let host = start_host_share(
            HostShareConfig::loopback(&broker.endpoint).unwrap(),
            Arc::clone(&terminal),
            Arc::clone(&writer),
            Arc::clone(&activity),
            HostShareSessionInfo {
                title: "Capacity ownership".into(),
                tool: "Codex".into(),
                metadata: test_session_metadata(),
            },
            test_attachment_target(),
            None,
        )
        .await
        .unwrap();
        let joined = join_live_share(
            BrokerUrlPolicy::LoopbackDevelopment,
            host.invite_text().unwrap(),
        )
        .await
        .unwrap();
        wait_for_active_viewer(&host).await;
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
        {
            let mut viewer_writer = joined.writer.lock().unwrap();
            viewer_writer.write_all(b"/resume").unwrap();
            viewer_writer.flush().unwrap();
        }
        timeout(TEST_TIMEOUT, async {
            loop {
                if captured.lock().unwrap().ends_with(b"/resume") {
                    break;
                }
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(*captured.lock().unwrap(), b"continue\x15/resume");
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
    }

    #[tokio::test]
    async fn host_share_round_trips_encrypted_session_lifecycle() {
        let broker = TestBroker::start().await;
        let screen = Arc::new(Mutex::new(ScreenBuffer::new(ScreenSize {
            cols: 20,
            rows: 4,
        })));
        let terminal = TerminalRuntime::new(Arc::clone(&screen));
        terminal.feed_output(b"host-ready");
        let captured_input = Arc::new(Mutex::new(Vec::new()));
        let writer: Arc<Mutex<Box<dyn Write + Send>>> =
            Arc::new(Mutex::new(Box::new(CaptureWriter {
                bytes: Arc::clone(&captured_input),
            })));
        let controller = start_host_share(
            HostShareConfig::loopback(&broker.endpoint).unwrap(),
            Arc::clone(&terminal),
            writer,
            Arc::new(SessionActivity::default()),
            HostShareSessionInfo {
                title: "Shared SSH session".to_owned(),
                tool: "Claude Code".to_owned(),
                metadata: test_session_metadata(),
            },
            test_attachment_target(),
            None,
        )
        .await
        .unwrap();

        let old_invite_text = controller.invite_text().unwrap();
        let old_invite =
            Invite::parse_with_policy(&old_invite_text, BrokerUrlPolicy::LoopbackDevelopment)
                .unwrap();
        assert_eq!(old_invite.broker_request_url().as_str(), broker.endpoint);

        let (mut joiner, client_id) = join_with_invite(&broker, &old_invite).await;
        let sid = old_invite.session_id();
        let room_key = old_invite.room_key();
        let mut inbound_tracker = SequenceTracker::default();
        let (snapshot_id, base_terminal_seq) =
            receive_host_bootstrap(&mut joiner, sid, client_id, room_key, &mut inbound_tracker)
                .await;
        assert_eq!(base_terminal_seq, TerminalSeq::ZERO);

        send_joiner_payload(
            &mut joiner,
            room_key,
            sid,
            client_id,
            1,
            RouteMetadataV1::TerminalSnapshotAck {
                snapshot_id,
                base_terminal_seq,
            },
            &SealedPayloadV1::TerminalSnapshotAck {
                snapshot_id,
                base_terminal_seq,
            },
        )
        .await;
        wait_for_active_viewer(&controller).await;

        terminal.feed_output(b"\r\nstreamed");
        match receive_host_payload(&mut joiner, room_key, sid, client_id, &mut inbound_tracker)
            .await
        {
            SealedPayloadV1::HostOutput {
                terminal_seq,
                reset,
                decoded_len,
                bytes,
            } => {
                assert_eq!(terminal_seq, TerminalSeq::new(1));
                // ADR-0257: the joiner's first output after its snapshot is a
                // reset frame, so a fresh decoder reads it.
                assert!(reset);
                let decoded = OutputDecoderV1::awaiting_reset()
                    .decode(reset, decoded_len, &bytes)
                    .unwrap();
                assert_eq!(decoded, b"\r\nstreamed");
            }
            other => panic!("expected compressed host output, got {other:?}"),
        }
        assert!(terminal.resize_with(24, 5, || {}));
        assert_eq!(
            receive_host_payload(&mut joiner, room_key, sid, client_id, &mut inbound_tracker,)
                .await,
            SealedPayloadV1::TerminalResize {
                terminal_seq: TerminalSeq::new(2),
                cols: 24,
                rows: 5,
            }
        );

        let viewer_input = b"echo from-joiner\r".to_vec();
        send_joiner_payload(
            &mut joiner,
            room_key,
            sid,
            client_id,
            1,
            RouteMetadataV1::ViewerInput {
                plaintext_len: u32::try_from(viewer_input.len()).unwrap(),
            },
            &SealedPayloadV1::ViewerInput {
                bytes: viewer_input.clone(),
            },
        )
        .await;
        timeout(TEST_TIMEOUT, async {
            loop {
                if *captured_input.lock().unwrap() == viewer_input {
                    return;
                }
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();

        controller.revoke_invite().unwrap();
        let rotated_invite_text = wait_for_rotated_invite(&controller, &old_invite_text).await;
        let rotated_invite =
            Invite::parse_with_policy(&rotated_invite_text, BrokerUrlPolicy::LoopbackDevelopment)
                .unwrap();
        assert_eq!(rotated_invite.session_id(), sid);

        let mut rejected_joiner = broker.connect().await;
        send_test_control(
            &mut rejected_joiner,
            &ControlFrameV1::Join {
                protocol_version: SHARE_PROTOCOL_VERSION,
                sid,
                token: old_invite.join_token().clone(),
            },
        )
        .await;
        assert!(matches!(
            receive_test_control(&mut rejected_joiner).await,
            ControlFrameV1::Error {
                code: ProtocolErrorCode::TokenRevoked
            }
        ));

        // Only an explicit stop closes the room (ADR-0293).
        controller.stop();
        drop(controller);
        loop {
            if let ControlFrameV1::Closed {
                sid: closed_sid,
                reason,
            } = receive_test_control(&mut joiner).await
            {
                assert_eq!(closed_sid, sid);
                assert_eq!(reason, RoomCloseReason::HostStopped);
                break;
            }
        }

        terminal.feed_output(b"\r\nafter-stop");
        let visible_text = {
            let screen = screen.lock().unwrap();
            let size = screen.size();
            let mut text = String::new();
            for row in 0..size.rows {
                for col in 0..size.cols {
                    text.push(screen.cell(row, col).ch);
                }
            }
            text
        };
        assert!(visible_text.contains("after-stop"));
    }

    #[tokio::test]
    async fn native_joiner_restores_terminal_and_round_trips_live_traffic() {
        let broker = TestBroker::start().await;
        let host_screen = Arc::new(Mutex::new(ScreenBuffer::new(ScreenSize {
            cols: 20,
            rows: 4,
        })));
        let host_terminal = TerminalRuntime::new(Arc::clone(&host_screen));
        host_terminal.feed_output(b"host-ready");
        let captured_input = Arc::new(Mutex::new(Vec::new()));
        let host_writer: Arc<Mutex<Box<dyn Write + Send>>> =
            Arc::new(Mutex::new(Box::new(CaptureWriter {
                bytes: Arc::clone(&captured_input),
            })));
        let host = start_host_share(
            HostShareConfig::loopback(&broker.endpoint).unwrap(),
            Arc::clone(&host_terminal),
            host_writer,
            Arc::new(SessionActivity::default()),
            HostShareSessionInfo {
                title: "Shared SSH session".to_owned(),
                tool: "Claude Code".to_owned(),
                metadata: test_session_metadata(),
            },
            test_attachment_target(),
            None,
        )
        .await
        .unwrap();

        let joined = join_live_share(
            BrokerUrlPolicy::LoopbackDevelopment,
            host.invite_text().unwrap(),
        )
        .await
        .unwrap();
        assert_eq!(joined.title, "Shared SSH session");
        assert_eq!(joined.tool, "Claude Code");
        assert_eq!(joined.metadata, test_session_metadata());
        assert!(matches!(
            joined.controller.display().phase,
            JoinSharePhase::Active
        ));
        wait_for_active_viewer(&host).await;

        let mut updated_metadata = test_session_metadata();
        updated_metadata.model = Some("claude-sonnet-4-6".to_owned());
        updated_metadata.git.as_mut().unwrap().branch = "live-share-metadata".to_owned();
        updated_metadata.subscription.as_mut().unwrap().week_pct = Some(62.0);
        host.update_metadata(updated_metadata.clone()).unwrap();
        timeout(TEST_TIMEOUT, async {
            loop {
                if joined.controller.display().metadata == updated_metadata {
                    return;
                }
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();

        let visible_text = |terminal: &Arc<TerminalRuntime>| {
            let screen = terminal.screen();
            let screen = screen.lock().unwrap();
            let size = screen.size();
            let mut text = String::new();
            for row in 0..size.rows {
                for col in 0..size.cols {
                    text.push(screen.cell(row, col).ch);
                }
            }
            text
        };
        assert!(visible_text(&joined.terminal).contains("host-ready"));

        host_terminal.feed_output(b"\r\nstreamed");
        timeout(TEST_TIMEOUT, async {
            loop {
                if visible_text(&joined.terminal).contains("streamed") {
                    return;
                }
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();

        assert!(host_terminal.resize_with(24, 5, || {}));
        timeout(TEST_TIMEOUT, async {
            loop {
                if joined.terminal.screen().lock().unwrap().size()
                    == (ScreenSize { cols: 24, rows: 5 })
                {
                    return;
                }
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();

        let viewer_input = b"echo from-native-joiner\r".to_vec();
        {
            let mut writer = joined.writer.lock().unwrap();
            writer.write_all(&viewer_input).unwrap();
            writer.flush().unwrap();
        }
        timeout(TEST_TIMEOUT, async {
            loop {
                if *captured_input.lock().unwrap() == viewer_input {
                    return;
                }
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();

        host.stop();
        drop(host);
        timeout(TEST_TIMEOUT, async {
            loop {
                if matches!(joined.controller.display().phase, JoinSharePhase::Ended(_)) {
                    return;
                }
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert!(matches!(
            joined.controller.display().phase,
            JoinSharePhase::Ended(reason) if reason == "sharing stopped"
        ));
    }

    /// ADR-0264: Enter from a viewer of a held pane asks the host to relaunch,
    /// and the relaunch keeps the share. The viewer sees the reset and the new
    /// process on the same stream, and its input reaches the new PTY.
    #[tokio::test]
    async fn viewer_enter_relaunches_a_held_pane_and_the_share_follows() {
        let broker = TestBroker::start().await;
        let host_screen = Arc::new(Mutex::new(ScreenBuffer::new(ScreenSize {
            cols: 20,
            rows: 4,
        })));
        let host_terminal = TerminalRuntime::new(Arc::clone(&host_screen));
        host_terminal.feed_output(b"\x1b[?1hold-process");
        let dead_input = Arc::new(Mutex::new(Vec::new()));
        let host_writer: Arc<Mutex<Box<dyn Write + Send>>> =
            Arc::new(Mutex::new(Box::new(CaptureWriter {
                bytes: Arc::clone(&dead_input),
            })));
        let activity = Arc::new(SessionActivity::default());
        let host = start_host_share(
            HostShareConfig::loopback(&broker.endpoint).unwrap(),
            Arc::clone(&host_terminal),
            Arc::clone(&host_writer),
            Arc::clone(&activity),
            HostShareSessionInfo {
                title: "Shared SSH session".to_owned(),
                tool: "Claude Code".to_owned(),
                metadata: test_session_metadata(),
            },
            test_attachment_target(),
            None,
        )
        .await
        .unwrap();
        let joined = join_live_share(
            BrokerUrlPolicy::LoopbackDevelopment,
            host.invite_text().unwrap(),
        )
        .await
        .unwrap();
        wait_for_active_viewer(&host).await;
        assert!(terminal_visible_text(&joined.terminal).contains("old-process"));
        assert!(
            joined
                .terminal
                .screen()
                .lock()
                .unwrap()
                .modes()
                .cursor_keys_application
        );

        // The child exits and the host holds the pane.
        activity.set_held(true);
        {
            let mut writer = joined.writer.lock().unwrap();
            writer.write_all(b"typed").unwrap();
            writer.write_all(b"\r").unwrap();
            writer.flush().unwrap();
        }
        timeout(TEST_TIMEOUT, async {
            while !activity.take_relaunch_request() {
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert!(
            dead_input.lock().unwrap().is_empty(),
            "a held pane's PTY gets nothing"
        );

        // The app relaunches in place the way `relaunch_session` does.
        host_terminal.begin_relaunch();
        let live_input = Arc::new(Mutex::new(Vec::new()));
        *host_writer.lock().unwrap() = Box::new(CaptureWriter {
            bytes: Arc::clone(&live_input),
        });
        activity.reset_for_relaunch();
        host_terminal.feed_output(b"new-process");
        timeout(TEST_TIMEOUT, async {
            loop {
                let text = terminal_visible_text(&joined.terminal);
                if text.contains("new-process") && !text.contains("old-process") {
                    return;
                }
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(
            terminal_visible_text(&joined.terminal),
            terminal_visible_text(&host_terminal),
            "the viewer mirrors the reset host grid"
        );
        assert!(
            !joined
                .terminal
                .screen()
                .lock()
                .unwrap()
                .modes()
                .cursor_keys_application,
            "the reset reached the viewer's modes"
        );
        assert!(matches!(host.display().phase, HostSharePhase::Active));
        assert!(matches!(
            joined.controller.display().phase,
            JoinSharePhase::Active
        ));

        {
            let mut writer = joined.writer.lock().unwrap();
            writer.write_all(b"after\r").unwrap();
            writer.flush().unwrap();
        }
        timeout(TEST_TIMEOUT, async {
            while *live_input.lock().unwrap() != b"after\r" {
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert!(dead_input.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn native_host_and_viewer_reconnect_with_a_fresh_snapshot() {
        let broker = TestBroker::start().await;
        let mut proxy = TestDisconnectProxy::start(&broker.endpoint).await;
        let host_terminal =
            TerminalRuntime::new(Arc::new(Mutex::new(ScreenBuffer::new(ScreenSize {
                cols: 32,
                rows: 5,
            }))));
        host_terminal.feed_output(b"before-outage");
        let captured_input = Arc::new(Mutex::new(Vec::new()));
        let writer: Arc<Mutex<Box<dyn Write + Send>>> =
            Arc::new(Mutex::new(Box::new(CaptureWriter {
                bytes: Arc::clone(&captured_input),
            })));
        let host = start_host_share(
            HostShareConfig::loopback(&proxy.endpoint).unwrap(),
            Arc::clone(&host_terminal),
            writer,
            Arc::new(SessionActivity::default()),
            HostShareSessionInfo {
                title: "Reconnect session".to_owned(),
                tool: "Claude Code".to_owned(),
                metadata: test_session_metadata(),
            },
            test_attachment_target(),
            None,
        )
        .await
        .unwrap();
        let joined = join_live_share(
            BrokerUrlPolicy::LoopbackDevelopment,
            host.invite_text().unwrap(),
        )
        .await
        .unwrap();
        wait_for_active_viewer(&host).await;
        let mounted_screen = joined.terminal.screen();

        proxy.pause_and_drop_host();
        timeout(TEST_TIMEOUT, async {
            loop {
                if matches!(host.display().phase, HostSharePhase::Reconnecting { .. })
                    && matches!(
                        joined.controller.display().phase,
                        JoinSharePhase::Reconnecting { .. }
                    )
                {
                    return;
                }
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();

        host_terminal.feed_output(b"\r\nduring-outage");
        assert!(
            joined
                .writer
                .lock()
                .unwrap()
                .write_all(b"must-not-buffer")
                .is_err()
        );
        proxy.resume();

        timeout(Duration::from_secs(6), async {
            loop {
                if host.display().phase == HostSharePhase::Active
                    && joined.controller.display().phase == JoinSharePhase::Active
                    && host.display().active_viewer_count == 1
                {
                    return;
                }
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert!(Arc::ptr_eq(&mounted_screen, &joined.terminal.screen()));
        assert!(terminal_visible_text(&joined.terminal).contains("during-outage"));

        let after = b"input-after-reconnect\r";
        joined.writer.lock().unwrap().write_all(after).unwrap();
        timeout(TEST_TIMEOUT, async {
            loop {
                if captured_input.lock().unwrap().ends_with(after) {
                    return;
                }
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
    }

    /// A broker that saves its rooms on shutdown (ADR-0254).
    async fn start_saving_broker(
        state_path: &std::path::Path,
    ) -> (
        std::net::SocketAddr,
        oneshot::Sender<()>,
        JoinHandle<io::Result<()>>,
    ) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let mut config = BrokerConfig::default();
        config.server.listen = address;
        config.server.public_ws_url = format!("ws://{address}/ws");
        config.server.state_path = Some(state_path.to_owned());
        let (stop, stopped) = oneshot::channel();
        let task = tokio::spawn(server::serve_with_shutdown(listener, config, async move {
            let _ = stopped.await;
        }));
        (address, stop, task)
    }

    /// Forwards each new connection to the current target, like the
    /// production proxy in front of a broker that restarts.
    async fn start_switchable_proxy(
        target: std::net::SocketAddr,
    ) -> (String, watch::Sender<std::net::SocketAddr>, JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("ws://{}/ws", listener.local_addr().unwrap());
        let (target_sender, target_receiver) = watch::channel(target);
        let task = tokio::spawn(async move {
            loop {
                let Ok((mut client, _address)) = listener.accept().await else {
                    return;
                };
                let target = *target_receiver.borrow();
                tokio::spawn(async move {
                    if let Ok(mut upstream) = TcpStream::connect(target).await {
                        let _ = copy_bidirectional(&mut client, &mut upstream).await;
                    }
                });
            }
        });
        (endpoint, target_sender, task)
    }

    #[tokio::test]
    async fn native_host_and_viewer_return_after_a_broker_restart() {
        let directory =
            std::env::temp_dir().join(format!("muxdock-live-share-restart-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let state_path = directory.join("rooms.json");
        let _ = std::fs::remove_file(&state_path);
        let (first_address, stop_first, first_task) = start_saving_broker(&state_path).await;
        let (endpoint, retarget, proxy_task) = start_switchable_proxy(first_address).await;

        let host_terminal =
            TerminalRuntime::new(Arc::new(Mutex::new(ScreenBuffer::new(ScreenSize {
                cols: 32,
                rows: 5,
            }))));
        host_terminal.feed_output(b"before-restart");
        let captured_input = Arc::new(Mutex::new(Vec::new()));
        let writer: Arc<Mutex<Box<dyn Write + Send>>> =
            Arc::new(Mutex::new(Box::new(CaptureWriter {
                bytes: Arc::clone(&captured_input),
            })));
        let host = start_host_share(
            HostShareConfig::loopback(&endpoint).unwrap(),
            Arc::clone(&host_terminal),
            writer,
            Arc::new(SessionActivity::default()),
            HostShareSessionInfo {
                title: "Restart session".to_owned(),
                tool: "Claude Code".to_owned(),
                metadata: test_session_metadata(),
            },
            test_attachment_target(),
            None,
        )
        .await
        .unwrap();
        let invite = host.invite_text().unwrap();
        let joined = join_live_share(BrokerUrlPolicy::LoopbackDevelopment, invite.clone())
            .await
            .unwrap();
        wait_for_active_viewer(&host).await;
        assert_eq!(
            joined.controller.clipboard_text(),
            host.clipboard_text().unwrap(),
            "a viewer copies the same link the host does"
        );

        stop_first.send(()).unwrap();
        timeout(TEST_TIMEOUT, first_task)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        timeout(TEST_TIMEOUT, async {
            loop {
                if matches!(host.display().phase, HostSharePhase::Reconnecting { .. })
                    && matches!(
                        joined.controller.display().phase,
                        JoinSharePhase::Reconnecting { .. }
                    )
                {
                    return;
                }
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("a broker restart must look like a network drop, not an ended share");
        host_terminal.feed_output(b"\r\nafter-restart");
        let (second_address, _stop_second, second_task) = start_saving_broker(&state_path).await;
        retarget.send(second_address).unwrap();

        timeout(Duration::from_secs(30), async {
            loop {
                if host.display().phase == HostSharePhase::Active
                    && joined.controller.display().phase == JoinSharePhase::Active
                    && host.display().active_viewer_count == 1
                {
                    return;
                }
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("host and viewer must come back on their own");
        assert_eq!(
            host.invite_text().unwrap(),
            invite,
            "the invite stays valid"
        );
        let visible = terminal_visible_text(&joined.terminal);
        assert!(
            visible.contains("after-restart"),
            "viewer shows {visible:?}"
        );

        let typed = b"typed-after-restart\r";
        joined.writer.lock().unwrap().write_all(typed).unwrap();
        timeout(TEST_TIMEOUT, async {
            loop {
                if captured_input.lock().unwrap().ends_with(typed) {
                    return;
                }
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        proxy_task.abort();
        second_task.abort();
    }

    #[tokio::test]
    async fn native_host_recovers_after_terminal_relay_failure() {
        let broker = TestBroker::start().await;
        let host_terminal =
            TerminalRuntime::new(Arc::new(Mutex::new(ScreenBuffer::new(ScreenSize {
                cols: 32,
                rows: 5,
            }))));
        host_terminal.feed_output(b"before-relay-failure");
        let host_writer: Arc<Mutex<Box<dyn Write + Send>>> =
            Arc::new(Mutex::new(Box::new(CaptureWriter {
                bytes: Arc::new(Mutex::new(Vec::new())),
            })));
        let host = start_host_share(
            HostShareConfig::loopback(&broker.endpoint).unwrap(),
            Arc::clone(&host_terminal),
            host_writer,
            Arc::new(SessionActivity::default()),
            HostShareSessionInfo {
                title: "Relay recovery".to_owned(),
                tool: "Claude Code".to_owned(),
                metadata: test_session_metadata(),
            },
            test_attachment_target(),
            None,
        )
        .await
        .unwrap();
        let joined = join_live_share(
            BrokerUrlPolicy::LoopbackDevelopment,
            host.invite_text().unwrap(),
        )
        .await
        .unwrap();
        wait_for_active_viewer(&host).await;

        host_terminal.record_host_share_failure(
            host.inner.generation,
            true,
            "test relay queue failure",
        );
        timeout(Duration::from_secs(6), async {
            loop {
                if host_terminal
                    .host_share_failure(host.inner.generation)
                    .is_none()
                    && host.display().phase == HostSharePhase::Active
                    && joined.controller.display().phase == JoinSharePhase::Active
                    && host.display().active_viewer_count == 1
                {
                    return;
                }
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();

        host_terminal.feed_output(b"after-relay-recovery");
        timeout(TEST_TIMEOUT, async {
            loop {
                if terminal_visible_text(&joined.terminal).contains("after-relay-recovery") {
                    return;
                }
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn native_joiner_fetches_multichunk_host_file_and_keeps_session_active() {
        let broker = TestBroker::start_with_attachment_credit(2).await;
        let host_terminal =
            TerminalRuntime::new(Arc::new(Mutex::new(ScreenBuffer::new(ScreenSize {
                cols: 20,
                rows: 4,
            }))));
        host_terminal.feed_output(b"host-ready");
        let host_writer: Arc<Mutex<Box<dyn Write + Send>>> =
            Arc::new(Mutex::new(Box::new(CaptureWriter {
                bytes: Arc::new(Mutex::new(Vec::new())),
            })));
        let fixture = tempfile::Builder::new()
            .prefix("muxdock-live-share-fetch-")
            .tempdir()
            .unwrap();
        let root = fixture.path().to_path_buf();
        let cache_root = root.join("joiner-cache");
        let data: Vec<u8> = (0..(BULK_CHUNK_MAX_BYTES * 5 + 29))
            .map(|index| u8::try_from(index % 251).unwrap())
            .collect();
        fs::write(root.join("shared.md"), &data).unwrap();
        let host = start_host_share(
            HostShareConfig::loopback(&broker.endpoint).unwrap(),
            host_terminal,
            host_writer,
            Arc::new(SessionActivity::default()),
            HostShareSessionInfo {
                title: "File fetch host".to_owned(),
                tool: "Claude Code".to_owned(),
                metadata: test_session_metadata(),
            },
            HostAttachmentTarget {
                dock_target: DockTarget::Local,
                local_cwd: root.clone(),
            },
            None,
        )
        .await
        .unwrap();
        let joined = join_live_share_with_staging_root(
            BrokerUrlPolicy::LoopbackDevelopment,
            host.invite_text().unwrap(),
            Some(cache_root.clone()),
        )
        .await
        .unwrap();
        wait_for_active_viewer(&host).await;

        let completion = joined
            .controller
            .request_file(Token {
                kind: TokenKind::Filename,
                text: "shared.md".to_owned(),
                line: Some(12),
            })
            .unwrap();
        let fetched = timeout(TEST_TIMEOUT, completion)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(fetched.display_name, "shared.md");
        assert!(fetched.local_path.starts_with(&cache_root));
        assert_eq!(fs::read(&fetched.local_path).unwrap(), data);
        assert!(matches!(
            joined.controller.display().file_fetch,
            Some(LiveShareFileFetchDisplay {
                phase: LiveShareFileFetchPhase::Completed,
                ..
            })
        ));
        timeout(TEST_TIMEOUT, async {
            loop {
                if matches!(
                    host.display().file_fetch,
                    Some(LiveShareFileFetchDisplay {
                        phase: LiveShareFileFetchPhase::Completed,
                        ..
                    })
                ) {
                    return;
                }
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert!(matches!(
            joined.controller.display().phase,
            JoinSharePhase::Active
        ));

        cleanup_staged_file(&fetched.local_path);
        drop(joined);
        drop(host);
        fixture.close().unwrap();
    }

    fn transcript_request_for(
        binding: Option<&str>,
        offset: u64,
        max_bytes: u32,
    ) -> TranscriptRequestV1 {
        TranscriptRequestV1 {
            request_id: RequestId::from_bytes([0x71; 16]),
            binding: binding.map(str::to_owned),
            offset,
            max_bytes,
        }
    }

    fn transcript_fixture(len: usize) -> (tempfile::TempDir, PathBuf, Vec<u8>) {
        let fixture = tempfile::Builder::new()
            .prefix("muxdock-live-share-transcript-")
            .tempdir()
            .unwrap();
        let path = fixture.path().join("abc.jsonl");
        let data: Vec<u8> = (0..len)
            .map(|index| u8::try_from(index % 251).unwrap())
            .collect();
        fs::write(&path, &data).unwrap();
        (fixture, path, data)
    }

    fn file_len_of(data: &[u8]) -> u64 {
        u64::try_from(data.len()).unwrap()
    }

    #[test]
    fn host_answers_transcript_requests_from_its_source() {
        let (fixture, path, data) = transcript_fixture(1000);
        let source = HostTranscriptSource {
            binding: Some("abc".to_owned()),
            location: Some(TranscriptLocation::Local(path)),
            status: Some(StatusHint::Running),
        };
        let answer = |request: TranscriptRequestV1| {
            let response = answer_transcript_request(&source, &request, Some(42));
            response.validate().unwrap();
            assert_eq!(response.request_id, request.request_id);
            assert_eq!(response.binding.as_deref(), Some("abc"));
            assert_eq!(response.status, Some(AgentStatusV1::Busy));
            assert_eq!(response.input_idle_ms, Some(42));
            response.read
        };

        assert_eq!(
            answer(transcript_request_for(Some("abc"), 0, 0)),
            TranscriptReadV1::Bytes {
                file_len: 1000,
                bytes: Vec::new(),
            },
            "a status request reads only the length"
        );
        assert_eq!(
            answer(transcript_request_for(Some("abc"), 100, 256)),
            TranscriptReadV1::Bytes {
                file_len: 1000,
                bytes: data[100..356].to_vec(),
            }
        );
        assert_eq!(
            answer(transcript_request_for(None, 900, 256)),
            TranscriptReadV1::Bytes {
                file_len: 1000,
                bytes: data[900..].to_vec(),
            },
            "no binding reads the current transcript"
        );
        assert_eq!(
            answer(transcript_request_for(Some("abc"), 5000, 16)),
            TranscriptReadV1::Bytes {
                file_len: 1000,
                bytes: Vec::new(),
            }
        );
        assert_eq!(
            answer(transcript_request_for(Some("other"), 0, 16)),
            TranscriptReadV1::BindingChanged
        );

        let unbound = HostTranscriptSource {
            binding: None,
            ..source.clone()
        };
        let read = |source: &HostTranscriptSource, binding: Option<&str>| {
            answer_transcript_request(source, &transcript_request_for(binding, 0, 16), None).read
        };
        assert_eq!(read(&unbound, None), TranscriptReadV1::Unbound);
        assert_eq!(
            read(&unbound, Some("abc")),
            TranscriptReadV1::BindingChanged
        );
        let not_found = HostTranscriptSource {
            location: None,
            ..source.clone()
        };
        assert_eq!(read(&not_found, Some("abc")), TranscriptReadV1::Missing);
        let not_written = HostTranscriptSource {
            location: Some(TranscriptLocation::Local(
                fixture.path().join("not-written.jsonl"),
            )),
            ..source.clone()
        };
        assert_eq!(read(&not_written, Some("abc")), TranscriptReadV1::Missing);
        let relay = HostTranscriptSource {
            location: Some(TranscriptLocation::Relay {
                binding: "abc".to_owned(),
            }),
            ..source
        };
        assert!(matches!(
            read(&relay, Some("abc")),
            TranscriptReadV1::Failed { .. }
        ));
        fixture.close().unwrap();
    }

    #[test]
    fn transcript_failure_reasons_fit_the_wire() {
        assert_eq!(transcript_failure_reason("  denied \0 "), "denied");
        assert_eq!(
            transcript_failure_reason(" "),
            "the transcript could not be read"
        );
        let long = transcript_failure_reason(&"é".repeat(TRANSCRIPT_REASON_MAX_BYTES));
        assert!(long.len() <= TRANSCRIPT_REASON_MAX_BYTES);
        assert!(long.starts_with('é'));
    }

    #[test]
    fn transcript_status_and_reads_convert_from_the_wire() {
        for (wire, hint) in [
            (AgentStatusV1::Idle, StatusHint::Idle),
            (AgentStatusV1::Busy, StatusHint::Running),
            (AgentStatusV1::Waiting, StatusHint::Waiting),
        ] {
            assert_eq!(status_hint_from_wire(wire), hint);
            assert_eq!(status_hint_to_wire(hint), wire);
        }
        let reply = |read| {
            transcript_reply_from_wire(TranscriptResponseV1 {
                request_id: RequestId::from_bytes([1; 16]),
                binding: Some("abc".to_owned()),
                status: Some(AgentStatusV1::Busy),
                input_idle_ms: Some(7),
                read,
            })
        };
        assert_eq!(
            reply(TranscriptReadV1::Bytes {
                file_len: 3,
                bytes: b"abc".to_vec(),
            }),
            TranscriptReply {
                binding: Some("abc".to_owned()),
                status: Some(StatusHint::Running),
                input_idle_ms: Some(7),
                read: RelayRead::Bytes {
                    file_len: 3,
                    bytes: b"abc".to_vec(),
                },
            }
        );
        assert_eq!(reply(TranscriptReadV1::Missing).read, RelayRead::Missing);
        assert_eq!(reply(TranscriptReadV1::Unbound).read, RelayRead::Unbound);
        assert_eq!(
            reply(TranscriptReadV1::BindingChanged).read,
            RelayRead::BindingChanged
        );
        assert_eq!(
            reply(TranscriptReadV1::Failed {
                reason: "busy".to_owned(),
            })
            .read,
            RelayRead::Failed("busy".to_owned())
        );
        assert_eq!(
            usize::try_from(LIVE_SHARE_CHUNK_BYTES).unwrap(),
            BULK_CHUNK_MAX_BYTES,
            "Session Connect asks for the ranges one Live Share frame carries"
        );
    }

    #[test]
    fn transcript_requests_are_bounded_and_need_an_active_relay() {
        let (queue, _receiver) = JoinTranscriptQueue::new();
        let mut held: Vec<_> = (0..JOINER_TRANSCRIPT_MAX_OUTSTANDING)
            .map(|_| queue.reserve().unwrap())
            .collect();
        assert!(queue.reserve().is_err());
        assert_eq!(
            queue.outstanding.load(Ordering::SeqCst),
            JOINER_TRANSCRIPT_MAX_OUTSTANDING,
            "a refused reservation is released"
        );
        drop(held.pop());
        let again = queue.reserve().unwrap();
        drop(again);
        drop(held);
        assert_eq!(queue.outstanding.load(Ordering::SeqCst), 0);

        let controller = JoinShareController::detached_for_test();
        assert!(
            controller
                .request_transcript(TranscriptQuery {
                    binding: None,
                    offset: 0,
                    max_bytes: LIVE_SHARE_CHUNK_BYTES + 1,
                })
                .is_err()
        );
        controller.set_phase_for_test(JoinSharePhase::Ended("over".to_owned()));
        assert!(
            controller
                .request_transcript(TranscriptQuery::status())
                .is_err()
        );
    }

    #[test]
    fn abandoned_transcript_requests_free_their_slots() {
        let (queue, _receiver) = JoinTranscriptQueue::new();
        let mut pending = HashMap::new();
        let mut kept = None;
        for index in 0..JOINER_TRANSCRIPT_MAX_OUTSTANDING {
            let (completion, reply) = oneshot::channel();
            let request_id = RequestId::from_bytes([u8::try_from(index).unwrap(); 16]);
            pending.insert(
                request_id,
                QueuedTranscriptRequest {
                    request: TranscriptRequestV1 {
                        request_id,
                        binding: None,
                        offset: 0,
                        max_bytes: 0,
                    },
                    completion,
                    _reservation: queue.reserve().unwrap(),
                },
            );
            if index == 0 {
                kept = Some(reply);
            }
        }
        assert!(queue.reserve().is_err());
        forget_abandoned_transcripts(&mut pending);
        assert_eq!(pending.len(), 1, "only the request still awaited stays");
        assert_eq!(queue.outstanding.load(Ordering::SeqCst), 1);
        fail_join_transcripts(&mut pending, "gone");
        assert_eq!(kept.unwrap().try_recv().unwrap(), Err("gone".to_owned()));
        assert_eq!(queue.outstanding.load(Ordering::SeqCst), 0);
    }

    async fn start_transcript_share(
        broker: &TestBroker,
        terminal: Arc<TerminalRuntime>,
        activity: Arc<SessionActivity>,
    ) -> (HostShareController, JoinedLiveShare) {
        let host_writer: Arc<Mutex<Box<dyn Write + Send>>> =
            Arc::new(Mutex::new(Box::new(CaptureWriter {
                bytes: Arc::new(Mutex::new(Vec::new())),
            })));
        let host = start_host_share(
            HostShareConfig::loopback(&broker.endpoint).unwrap(),
            terminal,
            host_writer,
            activity,
            HostShareSessionInfo {
                title: "Transcript host".to_owned(),
                tool: "Claude Code".to_owned(),
                metadata: test_session_metadata(),
            },
            test_attachment_target(),
            None,
        )
        .await
        .unwrap();
        let joined = join_live_share(
            BrokerUrlPolicy::LoopbackDevelopment,
            host.invite_text().unwrap(),
        )
        .await
        .unwrap();
        wait_for_active_viewer(&host).await;
        (host, joined)
    }

    async fn ask_transcript(
        controller: &JoinShareController,
        query: TranscriptQuery,
    ) -> TranscriptReply {
        let reply = controller.request_transcript(query).unwrap();
        timeout(TEST_TIMEOUT, reply)
            .await
            .unwrap()
            .unwrap()
            .unwrap()
    }

    fn ranged(binding: &str, offset: u64, max_bytes: u32) -> TranscriptQuery {
        TranscriptQuery {
            binding: Some(binding.to_owned()),
            offset,
            max_bytes,
        }
    }

    #[tokio::test]
    async fn native_joiner_reads_the_shared_transcript_from_the_host() {
        let broker = TestBroker::start().await;
        let terminal = TerminalRuntime::new(Arc::new(Mutex::new(ScreenBuffer::new(ScreenSize {
            cols: 20,
            rows: 4,
        }))));
        let activity = Arc::new(SessionActivity::default());
        let (host, joined) = start_transcript_share(&broker, terminal, Arc::clone(&activity)).await;
        let (fixture, path, data) = transcript_fixture(BULK_CHUNK_MAX_BYTES * 2 + 300);
        assert!(!host.transcript_wanted());
        host.set_transcript_source(HostTranscriptSource {
            binding: Some("abc".to_owned()),
            location: Some(TranscriptLocation::Local(path)),
            status: Some(StatusHint::Waiting),
        });
        activity.note_human_input();

        let status = ask_transcript(&joined.controller, TranscriptQuery::status()).await;
        assert_eq!(status.binding.as_deref(), Some("abc"));
        assert_eq!(status.status, Some(StatusHint::Waiting));
        assert!(status.input_idle_ms.is_some_and(|idle| idle < 60_000));
        assert_eq!(
            status.read,
            RelayRead::Bytes {
                file_len: file_len_of(&data),
                bytes: Vec::new(),
            }
        );
        assert!(host.transcript_wanted());

        let range = ask_transcript(
            &joined.controller,
            ranged("abc", 10, LIVE_SHARE_CHUNK_BYTES),
        )
        .await;
        assert_eq!(
            range.read,
            RelayRead::Bytes {
                file_len: file_len_of(&data),
                bytes: data[10..10 + BULK_CHUNK_MAX_BYTES].to_vec(),
            }
        );

        // The Session Connect read: consecutive ranges up to the end.
        let source = crate::relay_transcript::RelaySource::LiveShare(joined.controller.clone());
        let delta =
            crate::relay_transcript::read_relay_delta("abc", 5, source.chunk_bytes(), |query| {
                source.request(query)
            })
            .await
            .unwrap();
        assert_eq!(delta.bytes, data[5..]);
        assert_eq!(delta.file_len, file_len_of(&data));

        let moved = ask_transcript(&joined.controller, ranged("other", 0, 16)).await;
        assert_eq!(moved.read, RelayRead::BindingChanged);
        assert_eq!(moved.binding.as_deref(), Some("abc"));

        host.set_transcript_source(HostTranscriptSource {
            binding: Some("fresh".to_owned()),
            location: Some(TranscriptLocation::Local(
                fixture.path().join("fresh.jsonl"),
            )),
            status: Some(StatusHint::Idle),
        });
        let missing = ask_transcript(&joined.controller, ranged("fresh", 0, 0)).await;
        assert_eq!(missing.read, RelayRead::Missing);
        assert_eq!(missing.status, Some(StatusHint::Idle));

        host.set_transcript_source(HostTranscriptSource::default());
        let unbound = ask_transcript(&joined.controller, TranscriptQuery::status()).await;
        assert_eq!(unbound.read, RelayRead::Unbound);
        assert_eq!(unbound.binding, None);
        assert_eq!(unbound.status, None);

        assert_eq!(joined.controller.phase(), JoinSharePhase::Active);
        assert_eq!(host.display().phase, HostSharePhase::Active);
        drop(joined);
        drop(host);
        fixture.close().unwrap();
    }

    #[tokio::test]
    async fn a_pending_transcript_request_fails_when_the_relay_reconnects() {
        let broker = TestBroker::start().await;
        let terminal = TerminalRuntime::new(Arc::new(Mutex::new(ScreenBuffer::new(ScreenSize {
            cols: 20,
            rows: 4,
        }))));
        let (host, joined) = start_transcript_share(
            &broker,
            Arc::clone(&terminal),
            Arc::new(SessionActivity::default()),
        )
        .await;
        let (fixture, path, data) = transcript_fixture(64);
        host.set_transcript_source(HostTranscriptSource {
            binding: Some("abc".to_owned()),
            location: Some(TranscriptLocation::Local(path)),
            status: Some(StatusHint::Idle),
        });
        host.hold_transcript_answers_for_test(true);

        let mut pending = joined
            .controller
            .request_transcript(TranscriptQuery::status())
            .unwrap();
        timeout(TEST_TIMEOUT, async {
            loop {
                if host.transcript_wanted() {
                    return;
                }
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the host receives the request");
        assert!(matches!(
            pending.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));

        terminal.record_host_share_failure(host.inner.generation, true, "test relay queue failure");
        let failed = timeout(Duration::from_secs(6), &mut pending)
            .await
            .expect("a reconnect fails the pending request")
            .unwrap();
        assert!(failed.is_err(), "{failed:?}");

        timeout(Duration::from_secs(6), async {
            loop {
                if host.display().phase == HostSharePhase::Active
                    && joined.controller.phase() == JoinSharePhase::Active
                    && host.display().active_viewer_count == 1
                {
                    return;
                }
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        host.hold_transcript_answers_for_test(false);
        let status = ask_transcript(&joined.controller, TranscriptQuery::status()).await;
        assert_eq!(
            status.read,
            RelayRead::Bytes {
                file_len: file_len_of(&data),
                bytes: Vec::new(),
            },
            "the rejoined viewer, with its new client ID, is answered"
        );
        assert_eq!(
            joined
                .controller
                .inner
                .transcripts
                .outstanding
                .load(Ordering::SeqCst),
            0
        );
        drop(joined);
        drop(host);
        fixture.close().unwrap();
    }

    #[tokio::test]
    async fn native_joiner_relays_multichunk_attachment_and_keeps_session_active() {
        assert_native_attachment_batch(
            &[("report.bin", BULK_CHUNK_MAX_BYTES * 9 + 17)],
            2,
            TEST_TIMEOUT,
        )
        .await;
    }

    #[tokio::test]
    async fn native_joiner_relays_two_large_videos_in_drop_order() {
        // Explorer sizes from the report: both exceed 20 MiB and together exceed 40 MiB.
        assert_native_attachment_batch(
            &[("01.mp4", 28_461 * 1024), ("02.mp4", 34_638 * 1024)],
            8,
            Duration::from_secs(120),
        )
        .await;
    }

    async fn assert_native_attachment_batch(
        file_specs: &[(&str, usize)],
        credit_chunks: u32,
        transfer_timeout: Duration,
    ) {
        let broker = TestBroker::start_with_attachment_credit(credit_chunks).await;
        let host_screen = Arc::new(Mutex::new(ScreenBuffer::new(ScreenSize {
            cols: 20,
            rows: 4,
        })));
        let host_terminal = TerminalRuntime::new(host_screen);
        host_terminal.feed_output(b"host-ready");
        let captured_input = Arc::new(Mutex::new(Vec::new()));
        let host_writer: Arc<Mutex<Box<dyn Write + Send>>> =
            Arc::new(Mutex::new(Box::new(CaptureWriter {
                bytes: Arc::clone(&captured_input),
            })));
        let test_id = TransferId::generate().unwrap().to_base64url();
        let root = std::env::temp_dir().join(format!("muxdock-live-share-{test_id}"));
        fs::create_dir_all(&root).unwrap();
        let host = start_host_share(
            HostShareConfig::loopback(&broker.endpoint).unwrap(),
            Arc::clone(&host_terminal),
            host_writer,
            Arc::new(SessionActivity::default()),
            HostShareSessionInfo {
                title: "Shared SSH session".to_owned(),
                tool: "Claude Code".to_owned(),
                metadata: test_session_metadata(),
            },
            HostAttachmentTarget {
                dock_target: DockTarget::Local,
                local_cwd: root.clone(),
            },
            None,
        )
        .await
        .unwrap();
        let joined = join_live_share(
            BrokerUrlPolicy::LoopbackDevelopment,
            host.invite_text().unwrap(),
        )
        .await
        .unwrap();
        wait_for_active_viewer(&host).await;

        let data_for = |size| {
            (0..size)
                .map(|index| u8::try_from(index % 251).unwrap())
                .collect::<Vec<_>>()
        };
        let items = file_specs
            .iter()
            .map(|(name, size)| {
                let path = root.join(name);
                fs::write(&path, data_for(*size)).unwrap();
                IngestItem::Path(path)
            })
            .collect();
        joined
            .controller
            .send_attachments(prepare_attachments(items).unwrap())
            .unwrap();

        timeout(transfer_timeout, async {
            loop {
                if matches!(
                    joined.controller.display().attachment,
                    Some(LiveShareAttachmentDisplay {
                        phase: LiveShareAttachmentPhase::Completed,
                        ..
                    })
                ) && joined
                    .controller
                    .inner
                    .attachment_budget
                    .lock()
                    .unwrap()
                    .items
                    == 0
                {
                    return;
                }
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();

        let upload_dir = root.join(".muxdock/upload");
        let uploaded_files: Vec<_> = fs::read_dir(&upload_dir)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        assert_eq!(uploaded_files.len(), file_specs.len());
        let mut expected_input = String::new();
        for (name, size) in file_specs {
            let stem = Path::new(name).file_stem().unwrap().to_string_lossy();
            let uploaded = uploaded_files
                .iter()
                .find(|path| {
                    path.file_name()
                        .unwrap()
                        .to_string_lossy()
                        .starts_with(&format!("{stem}-"))
                })
                .expect("unique staged upload");
            assert_eq!(fs::read(uploaded).unwrap(), data_for(*size));
            let reference = uploaded
                .strip_prefix(&root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            expected_input.push_str(" @");
            expected_input.push_str(&reference);
            expected_input.push(' ');
        }
        let injected = String::from_utf8(captured_input.lock().unwrap().clone()).unwrap();
        assert_eq!(injected, expected_input);
        assert!(joined.controller.display().last_attachment_error.is_none());
        assert!(matches!(
            joined.controller.display().phase,
            JoinSharePhase::Active
        ));
        assert!(matches!(
            host.display().attachment,
            Some(LiveShareAttachmentDisplay {
                phase: LiveShareAttachmentPhase::Completed,
                ..
            })
        ));

        let after = b"after-attachment\r";
        joined.writer.lock().unwrap().write_all(after).unwrap();
        timeout(TEST_TIMEOUT, async {
            loop {
                if captured_input.lock().unwrap().ends_with(after) {
                    return;
                }
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();

        drop(joined);
        drop(host);
        fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn rejected_attachment_is_transfer_local() {
        let broker = TestBroker::start().await;
        let host_terminal =
            TerminalRuntime::new(Arc::new(Mutex::new(ScreenBuffer::new(ScreenSize {
                cols: 20,
                rows: 4,
            }))));
        let captured_input = Arc::new(Mutex::new(Vec::new()));
        let host_writer: Arc<Mutex<Box<dyn Write + Send>>> =
            Arc::new(Mutex::new(Box::new(CaptureWriter {
                bytes: Arc::clone(&captured_input),
            })));
        let host = start_host_share(
            HostShareConfig::loopback(&broker.endpoint).unwrap(),
            host_terminal,
            host_writer,
            Arc::new(SessionActivity::default()),
            HostShareSessionInfo {
                title: "Unsupported attachment target".to_owned(),
                tool: "Shell".to_owned(),
                metadata: test_session_metadata(),
            },
            HostAttachmentTarget {
                dock_target: DockTarget::Unsupported,
                local_cwd: std::env::temp_dir(),
            },
            None,
        )
        .await
        .unwrap();
        let joined = join_live_share(
            BrokerUrlPolicy::LoopbackDevelopment,
            host.invite_text().unwrap(),
        )
        .await
        .unwrap();
        wait_for_active_viewer(&host).await;

        joined
            .controller
            .send_attachments(vec![LiveShareAttachment {
                kind: AttachmentKindV1::File,
                display_name: "rejected.txt".to_owned(),
                mime: None,
                data: b"not staged".to_vec(),
            }])
            .unwrap();
        timeout(TEST_TIMEOUT, async {
            loop {
                if matches!(
                    joined.controller.display().attachment,
                    Some(LiveShareAttachmentDisplay {
                        phase: LiveShareAttachmentPhase::Failed(_),
                        ..
                    })
                ) {
                    return;
                }
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();

        assert!(matches!(
            joined.controller.display().phase,
            JoinSharePhase::Active
        ));
        assert!(matches!(host.display().phase, HostSharePhase::Active));
        let after = b"input-after-rejection\r";
        joined.writer.lock().unwrap().write_all(after).unwrap();
        timeout(TEST_TIMEOUT, async {
            loop {
                if captured_input.lock().unwrap().ends_with(after) {
                    return;
                }
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
    }

    /// Keeps what a share saves, like the app's store (ADR-0293).
    #[derive(Default)]
    struct RecordingRooms {
        saved: Mutex<Option<SavedHostRoom>>,
        released: AtomicBool,
        forgotten: AtomicBool,
    }

    impl HostRoomStore for RecordingRooms {
        fn save(&self, room: &SavedHostRoom) {
            *self.saved.lock().unwrap() = Some(room.clone());
        }

        fn touch(&self, _sid: SessionId) {}

        fn release(&self, _sid: SessionId) {
            self.released.store(true, Ordering::Relaxed);
        }

        fn forget(&self, _sid: SessionId) {
            self.forgotten.store(true, Ordering::Relaxed);
        }
    }

    fn small_terminal(text: &[u8]) -> Arc<TerminalRuntime> {
        let terminal = TerminalRuntime::new(Arc::new(Mutex::new(ScreenBuffer::new(ScreenSize {
            cols: 32,
            rows: 5,
        }))));
        terminal.feed_output(text);
        terminal
    }

    fn capture_writer() -> (Arc<Mutex<Vec<u8>>>, Arc<Mutex<Box<dyn Write + Send>>>) {
        let bytes = Arc::new(Mutex::new(Vec::new()));
        let writer: Arc<Mutex<Box<dyn Write + Send>>> =
            Arc::new(Mutex::new(Box::new(CaptureWriter {
                bytes: Arc::clone(&bytes),
            })));
        (bytes, writer)
    }

    async fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
        if timeout(Duration::from_secs(6), async {
            while !done() {
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .is_err()
        {
            panic!("timed out waiting until {what}");
        }
    }

    #[test]
    fn a_resumed_run_starts_above_every_earlier_sequence() {
        // A first restart starts at the clock.
        assert_eq!(
            next_sequence_base(0, 1_800_000_000_000_000),
            1_800_000_000_000_000
        );
        // A clock that went back still leaves room for the earlier run.
        let earlier = 1_800_000_000_000_000;
        assert_eq!(
            next_sequence_base(earlier, earlier - 1_000_000),
            earlier + (1 << 32)
        );
        assert_eq!(next_sequence_base(u64::MAX - 1, 0), u64::MAX);
    }

    #[tokio::test]
    async fn a_restarted_host_takes_its_room_back_and_the_old_link_still_joins() {
        let broker = TestBroker::start().await;
        let rooms = Arc::new(RecordingRooms::default());
        let (_first_input, first_writer) = capture_writer();
        let host = start_host_share(
            HostShareConfig::loopback(&broker.endpoint).unwrap(),
            small_terminal(b"first-run"),
            first_writer,
            Arc::new(SessionActivity::default()),
            HostShareSessionInfo {
                title: "Restart session".to_owned(),
                tool: "Claude Code".to_owned(),
                metadata: test_session_metadata(),
            },
            test_attachment_target(),
            Some(Arc::clone(&rooms) as Arc<dyn HostRoomStore>),
        )
        .await
        .unwrap();
        let link = host.invite_text().unwrap();
        let joined = join_live_share(BrokerUrlPolicy::LoopbackDevelopment, link.clone())
            .await
            .unwrap();
        wait_for_active_viewer(&host).await;

        // MuxDock quits: the controller goes without a stop.
        drop(host);
        wait_until("the share left its room", || {
            rooms.released.load(Ordering::Relaxed)
        })
        .await;
        assert!(!rooms.forgotten.load(Ordering::Relaxed));
        let saved = rooms.saved.lock().unwrap().clone().unwrap();
        assert_eq!(saved.viewers.len(), 1, "the first viewer is remembered");
        wait_until("the viewer sees the host offline", || {
            matches!(
                joined.controller.display().phase,
                JoinSharePhase::Reconnecting { .. }
            )
        })
        .await;

        // MuxDock starts again and the same Agent session opens.
        let second_terminal = small_terminal(b"second-run");
        let (second_input, second_writer) = capture_writer();
        let resumed = resume_host_share(
            BrokerUrlPolicy::LoopbackDevelopment,
            saved.clone(),
            Arc::clone(&second_terminal),
            second_writer,
            Arc::new(SessionActivity::default()),
            HostShareSessionInfo {
                title: "Restart session".to_owned(),
                tool: "Claude Code".to_owned(),
                metadata: test_session_metadata(),
            },
            test_attachment_target(),
            Arc::clone(&rooms) as Arc<dyn HostRoomStore>,
        )
        .unwrap();
        assert_eq!(resumed.invite_text().unwrap(), link, "the same link");
        assert_eq!(resumed.room_id(), saved.sid);
        wait_until("the room is taken back", || {
            resumed.display().phase == HostSharePhase::Active
        })
        .await;

        // The viewer that waited comes back to the new run.
        wait_until("the old viewer sees the new run", || {
            joined.controller.display().phase == JoinSharePhase::Active
                && terminal_visible_text(&joined.terminal).contains("second-run")
        })
        .await;
        second_terminal.feed_output(b"\r\nafter-restart");
        wait_until("new output reaches the viewer", || {
            terminal_visible_text(&joined.terminal).contains("after-restart")
        })
        .await;
        joined.writer.lock().unwrap().write_all(b"typed\r").unwrap();
        wait_until("viewer input reaches the new run", || {
            second_input.lock().unwrap().ends_with(b"typed\r")
        })
        .await;

        let resaved = rooms.saved.lock().unwrap().clone().unwrap();
        assert!(resaved.sequence_base >= saved.sequence_base + (1 << 32));
        assert!(
            resaved.viewers.len() >= 2,
            "the old viewer rejoined under a new id"
        );
        assert!(resaved.viewers.starts_with(&saved.viewers));

        // Stopping closes the room for good.
        drop(joined);
        resumed.stop();
        wait_until("the stopped room is forgotten", || {
            rooms.forgotten.load(Ordering::Relaxed)
        })
        .await;
        assert!(
            join_live_share(BrokerUrlPolicy::LoopbackDevelopment, link)
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn a_room_the_relay_dropped_ends_the_resumed_share_and_is_forgotten() {
        let broker = TestBroker::start().await;
        let rooms = Arc::new(RecordingRooms::default());
        let (_input, writer) = capture_writer();
        let host = start_host_share(
            HostShareConfig::loopback(&broker.endpoint).unwrap(),
            small_terminal(b"run"),
            writer,
            Arc::new(SessionActivity::default()),
            HostShareSessionInfo {
                title: "Dropped room".to_owned(),
                tool: "Claude Code".to_owned(),
                metadata: test_session_metadata(),
            },
            test_attachment_target(),
            Some(Arc::clone(&rooms) as Arc<dyn HostRoomStore>),
        )
        .await
        .unwrap();
        let saved = rooms.saved.lock().unwrap().clone().unwrap();
        host.stop();
        wait_until("the stopped room is forgotten", || {
            rooms.forgotten.load(Ordering::Relaxed)
        })
        .await;
        rooms.forgotten.store(false, Ordering::Relaxed);

        let (_input, writer) = capture_writer();
        let resumed = resume_host_share(
            BrokerUrlPolicy::LoopbackDevelopment,
            saved,
            small_terminal(b"again"),
            writer,
            Arc::new(SessionActivity::default()),
            HostShareSessionInfo {
                title: "Dropped room".to_owned(),
                tool: "Claude Code".to_owned(),
                metadata: test_session_metadata(),
            },
            test_attachment_target(),
            Arc::clone(&rooms) as Arc<dyn HostRoomStore>,
        )
        .unwrap();
        wait_until("the resumed share ends", || {
            matches!(resumed.display().phase, HostSharePhase::Ended(_))
        })
        .await;
        assert!(rooms.forgotten.load(Ordering::Relaxed));
        assert!(!rooms.released.load(Ordering::Relaxed));
    }

    #[test]
    fn frames_from_a_viewer_of_an_earlier_run_are_refused() {
        let room_key = RoomKey::generate().unwrap();
        let sid = SessionId::from_bytes([3; 16]);
        let earlier = ClientId::from_bytes([4; 16]);
        let current = ClientId::from_bytes([5; 16]);
        let (input, writer) = capture_writer();
        let terminal = small_terminal(b"");
        let (terminal_sender, _terminal_receiver) = mpsc::channel(4);
        let generation = terminal.attach_host_share(terminal_sender.clone()).unwrap();
        let rooms = Arc::new(RecordingRooms::default());
        let context = HostRunContext {
            sid,
            resume_token: HostResumeToken::from_bytes([6; 32]),
            room_key: room_key.clone(),
            config: HostShareConfig::loopback("ws://127.0.0.1:9/ws").unwrap(),
            label: None,
            tool: "Claude Code".to_owned(),
            metadata: Arc::new(Mutex::new(metadata_to_wire(test_session_metadata()))),
            terminal,
            terminal_sender,
            generation,
            writer,
            activity: Arc::new(SessionActivity::default()),
            attachment_target: test_attachment_target(),
            attachment_credit_chunks: 8,
            status: Arc::new(Mutex::new(HostShareStatus {
                invite: None,
                viewer_count: 0,
                active_viewer_count: 0,
                phase: HostSharePhase::Active,
                attachment: None,
                last_attachment_error: None,
                attachment_settled_at: None,
                file_fetch: None,
            })),
            transcript: Arc::new(Mutex::new(HostTranscriptState::default())),
            rooms: Some(Arc::clone(&rooms) as Arc<dyn HostRoomStore>),
            sequence_base: 1 << 40,
            retired_viewers: HashSet::from([earlier]),
            viewers: Mutex::new(vec![earlier]),
            room_kept: AtomicBool::new(false),
            room_saved: AtomicBool::new(true),
        };
        assert!(!context.note_viewer(earlier), "an old id is a replay");
        assert!(context.note_viewer(current));

        let frame = |sender: ClientId, bytes: &[u8]| {
            let payload = SealedPayloadV1::ViewerInput {
                bytes: bytes.to_vec(),
            };
            let envelope = sealed::seal(
                &room_key,
                sid,
                SenderId::Joiner(sender),
                1,
                RouteMetadataV1::ViewerInput {
                    plaintext_len: u32::try_from(bytes.len()).unwrap(),
                },
                &payload,
            )
            .unwrap();
            sealed::encode(&envelope).unwrap()
        };
        let mut tracker = SequenceTracker::default();
        let mut attachments = HashMap::new();
        assert!(
            handle_binary(
                &frame(earlier, b"replayed"),
                &mut tracker,
                &mut attachments,
                &context
            )
            .is_err()
        );
        assert!(input.lock().unwrap().is_empty());
        handle_binary(
            &frame(current, b"fresh"),
            &mut tracker,
            &mut attachments,
            &context,
        )
        .unwrap();
        assert_eq!(input.lock().unwrap().as_slice(), b"fresh");
    }
}
