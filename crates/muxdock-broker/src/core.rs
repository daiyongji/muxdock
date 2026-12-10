use std::{
    collections::HashMap,
    fmt,
    net::IpAddr,
    sync::Arc,
    time::{Duration, Instant},
};

use muxdock_share_proto::{
    ATTACHMENT_MAX_BYTES, BULK_CHUNK_MAX_BYTES,
    bootstrap::{
        ActiveTerminalStream, BootstrapError, BootstrapLimits, BootstrapWindow,
        SequencedTerminalEvent, SnapshotBoundary, TerminalEventKind,
    },
    control::{ClientPresence, JoinerPhase},
    error::{AttachmentAbortReason, ProtocolErrorCode, RoomCloseReason},
    ids::{ClientId, HostResumeToken, JoinToken, SessionId, SnapshotId, TransferId},
    payload::{RouteMetadataV1, SenderId, TerminalSeq},
    sealed::{EnvelopeError, SealedEnvelopeV1, SequenceTracker},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::{
    budget::RelayFrame,
    metrics::{RelayDirection, RelayTrafficSnapshot, RoomTraffic},
    source,
};

/// Process-local identity for one accepted WebSocket.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ConnectionId(u64);

impl ConnectionId {
    #[must_use]
    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

/// Host connection of a room restored from a previous process (ADR-0254).
/// The server numbers connections from 1, so this never names a live socket.
const RESTORED_HOST: ConnectionId = ConnectionId(0);

/// Immutable one-way digest of a current room join token.
#[derive(Clone, PartialEq, Eq)]
pub struct JoinTokenDigest([u8; 32]);

impl JoinTokenDigest {
    #[must_use]
    pub fn from_token(token: &JoinToken) -> Self {
        Self(Sha256::digest(token.expose_secret()).into())
    }

    #[must_use]
    pub fn verifies(&self, token: &JoinToken) -> bool {
        let candidate: [u8; 32] = Sha256::digest(token.expose_secret()).into();
        bool::from(self.0.ct_eq(&candidate))
    }

    #[must_use]
    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl fmt::Debug for JoinTokenDigest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("JoinTokenDigest(<redacted>)")
    }
}

/// Immutable one-way digest of a room's host-resume bearer.
#[derive(Clone, PartialEq, Eq)]
pub struct HostResumeTokenDigest([u8; 32]);

impl HostResumeTokenDigest {
    #[must_use]
    pub fn from_token(token: &HostResumeToken) -> Self {
        Self(Sha256::digest(token.expose_secret()).into())
    }

    #[must_use]
    pub fn verifies(&self, token: &HostResumeToken) -> bool {
        let candidate: [u8; 32] = Sha256::digest(token.expose_secret()).into();
        bool::from(self.0.ct_eq(&candidate))
    }
}

impl fmt::Debug for HostResumeTokenDigest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("HostResumeTokenDigest(<redacted>)")
    }
}

/// One Live Share room as it outlives a broker restart (ADR-0254).
///
/// It holds the room's identity, opener and token digests, never a token, a
/// room key or relayed content. Bridge rooms are never saved: they have no
/// host-resume lifecycle.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SavedRoom {
    pub sid: SessionId,
    pub opened_by: IpAddr,
    pub join_token_digest: [u8; 32],
    pub host_resume_token_digest: [u8; 32],
    pub invite_generation: u64,
    pub last_terminal_seq: TerminalSeq,
    pub allow_input: bool,
    /// Room age when it was saved.
    pub age_ms: u64,
    /// How long the host had already been away; `None` while it was connected.
    pub host_offline_ms: Option<u64>,
}

impl fmt::Debug for SavedRoom {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SavedRoom")
            .field("sid", &self.sid)
            .field("invite_generation", &self.invite_generation)
            .field("host_offline_ms", &self.host_offline_ms)
            .finish_non_exhaustive()
    }
}

/// Admission limits enforced by the deterministic room core.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CoreLimits {
    pub max_connections: usize,
    pub max_rooms: usize,
    /// Open sockets one source may hold (ADR-0253). Loopback is not capped.
    pub max_connections_per_source: usize,
    /// Rooms one source may have opened, suspended ones included (ADR-0253).
    pub max_rooms_per_source: usize,
    pub max_joiners_per_room: usize,
    pub bootstrap_max_frames: usize,
    pub bootstrap_max_bytes: usize,
    pub attachment_max_bytes: u64,
    pub attachment_credit_chunks: u32,
}

/// Current role and room binding of one WebSocket.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectionBinding {
    Unauthenticated,
    Host { sid: SessionId },
    Joiner { sid: SessionId, client_id: ClientId },
}

#[derive(Debug)]
struct ConnectionState {
    binding: ConnectionBinding,
    connected_at: Instant,
    source: IpAddr,
}

#[derive(Debug)]
struct SnapshotRelayState {
    snapshot_id: SnapshotId,
    base_terminal_seq: TerminalSeq,
    compressed_size: u64,
    received_bytes: u64,
    next_chunk_index: u32,
    finished: bool,
}

#[derive(Debug)]
struct JoinerBootstrapState {
    window: BootstrapWindow<RelayFrame>,
    snapshot: Option<SnapshotRelayState>,
}

#[derive(Debug)]
enum JoinerRelayState {
    Bootstrapping(JoinerBootstrapState),
    CatchingUp(ActiveTerminalStream),
    Active(ActiveTerminalStream),
    Failed,
}

impl JoinerRelayState {
    const fn phase(&self) -> JoinerPhase {
        match self {
            Self::Active(_) => JoinerPhase::Active,
            Self::Bootstrapping(_) | Self::CatchingUp(_) | Self::Failed => {
                JoinerPhase::Bootstrapping
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AttachmentTransferPhase {
    FetchRequested,
    Offered,
    Streaming,
    AwaitingResult,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AttachmentTransferDirection {
    JoinerToHost,
    HostToJoiner,
}

#[derive(Debug, Clone, Copy)]
struct AttachmentChunkRoute {
    client_id: ClientId,
    direction: AttachmentTransferDirection,
    transfer_id: TransferId,
    chunk_index: u32,
    plaintext_len: u32,
}

#[derive(Debug, Clone, Copy)]
struct AttachmentAckRoute {
    client_id: ClientId,
    direction: AttachmentTransferDirection,
    transfer_id: TransferId,
    next_chunk_index: u32,
    credit_chunks: u32,
}

#[derive(Debug)]
struct AttachmentTransferState {
    transfer_id: TransferId,
    direction: AttachmentTransferDirection,
    phase: AttachmentTransferPhase,
    started_at: Instant,
    last_activity_at: Instant,
    declared_size: Option<u64>,
    bytes_seen: u64,
    next_chunk_index: u32,
    acknowledged_through: u32,
    credit_end_exclusive: u32,
}

impl AttachmentTransferState {
    fn total_chunks(&self) -> Option<u32> {
        self.declared_size.map(attachment_total_chunks)
    }
}

/// Broker-visible state for one attached joiner.
#[derive(Debug)]
pub struct JoinerState {
    connection_id: ConnectionId,
    joined_at: Instant,
    last_activity_at: Instant,
    relay: JoinerRelayState,
    attachment: Option<AttachmentTransferState>,
}

impl JoinerState {
    #[must_use]
    pub const fn connection_id(&self) -> ConnectionId {
        self.connection_id
    }

    #[must_use]
    pub const fn joined_at(&self) -> Instant {
        self.joined_at
    }

    #[must_use]
    pub const fn last_activity_at(&self) -> Instant {
        self.last_activity_at
    }

    #[must_use]
    pub const fn phase(&self) -> JoinerPhase {
        self.relay.phase()
    }
}

/// Broker-visible in-memory state for one live host room.
#[derive(Debug)]
pub struct RoomState {
    sid: SessionId,
    host_connection_id: ConnectionId,
    /// Source of the connection that opened the room. A resumed host keeps
    /// counting against it.
    opened_by: IpAddr,
    join_token_digest: JoinTokenDigest,
    host_resume_token_digest: HostResumeTokenDigest,
    host_disconnected_at: Option<Instant>,
    invite_generation: u64,
    last_terminal_seq: TerminalSeq,
    created_at: Instant,
    last_activity_at: Instant,
    allow_input: bool,
    bridge: bool,
    attachment_max_bytes: u64,
    attachment_credit_chunks: u32,
    traffic: Arc<RoomTraffic>,
    joiners: HashMap<ClientId, JoinerState>,
    sequence_tracker: SequenceTracker,
}

impl RoomState {
    #[must_use]
    pub const fn sid(&self) -> SessionId {
        self.sid
    }

    #[must_use]
    pub const fn host_connection_id(&self) -> ConnectionId {
        self.host_connection_id
    }

    #[must_use]
    pub const fn host_disconnected_at(&self) -> Option<Instant> {
        self.host_disconnected_at
    }

    #[must_use]
    pub const fn join_token_digest(&self) -> &JoinTokenDigest {
        &self.join_token_digest
    }

    #[must_use]
    pub const fn last_terminal_seq(&self) -> TerminalSeq {
        self.last_terminal_seq
    }

    #[must_use]
    pub const fn created_at(&self) -> Instant {
        self.created_at
    }

    #[must_use]
    pub const fn last_activity_at(&self) -> Instant {
        self.last_activity_at
    }

    #[must_use]
    pub const fn allow_input(&self) -> bool {
        self.allow_input
    }

    #[must_use]
    pub fn joiner(&self, client_id: ClientId) -> Option<&JoinerState> {
        self.joiners.get(&client_id)
    }

    #[must_use]
    pub fn joiner_count(&self) -> usize {
        self.joiners.len()
    }

    fn presence(&self) -> Vec<ClientPresence> {
        let mut clients: Vec<_> = self
            .joiners
            .iter()
            .map(|(client_id, joiner)| ClientPresence {
                client_id: *client_id,
                phase: joiner.phase(),
            })
            .collect();
        clients.sort_unstable_by_key(|client| client.client_id);
        clients
    }

    fn member_connections(&self) -> Vec<ConnectionId> {
        let mut joiners: Vec<_> = self
            .joiners
            .iter()
            .map(|(client_id, joiner)| (*client_id, joiner.connection_id))
            .collect();
        joiners.sort_unstable_by_key(|(client_id, _)| *client_id);
        let mut connections = Vec::with_capacity(joiners.len() + 1);
        connections.push(self.host_connection_id);
        connections.extend(joiners.into_iter().map(|(_, connection_id)| connection_id));
        connections
    }

    // One exhaustive (sender, route) table keeps every role check reviewable.
    #[allow(clippy::too_many_lines)]
    fn route_sealed(
        &mut self,
        sender: SenderId,
        metadata: &RouteMetadataV1,
        frame: RelayFrame,
        now: Instant,
    ) -> Result<RelayOutcome, RelayFailure> {
        let execution_route = matches!(
            metadata,
            RouteMetadataV1::ExecutionCapabilities
                | RouteMetadataV1::ExecutionRequest { .. }
                | RouteMetadataV1::ExecutionEvent
                | RouteMetadataV1::CapabilityRequest { .. }
                | RouteMetadataV1::CapabilityEvent
        );
        if self.bridge != execution_route {
            return Err(RelayFailure::fatal(ProtocolErrorCode::InvalidRole));
        }
        if matches!(
            metadata,
            RouteMetadataV1::AttachmentOffer { .. }
                | RouteMetadataV1::AttachmentChunk { .. }
                | RouteMetadataV1::AttachmentFinish { .. }
                | RouteMetadataV1::AttachmentAck { .. }
                | RouteMetadataV1::AttachmentResult { .. }
                | RouteMetadataV1::FileFetchRequest { .. }
                | RouteMetadataV1::FileFetchResponse { .. }
        ) {
            return self.route_attachment(sender, metadata, frame, now);
        }
        self.last_activity_at = now;
        match (sender, metadata) {
            (SenderId::Host, RouteMetadataV1::SessionInfo) => Ok(self.relay_session_info(&frame)),
            (SenderId::Host, RouteMetadataV1::HostOutput { terminal_seq, .. }) => {
                self.relay_terminal_event(*terminal_seq, TerminalEventKind::HostOutput, &frame)
            }
            (SenderId::Host, RouteMetadataV1::TerminalResize { terminal_seq }) => {
                self.relay_terminal_event(*terminal_seq, TerminalEventKind::TerminalResize, &frame)
            }
            (
                SenderId::Host,
                RouteMetadataV1::TerminalSnapshotBegin {
                    snapshot_id,
                    target_client_id,
                    base_terminal_seq,
                    compressed_size,
                    ..
                },
            ) => Ok(self.relay_snapshot_begin(
                *snapshot_id,
                *target_client_id,
                *base_terminal_seq,
                *compressed_size,
                frame,
            )),
            (
                SenderId::Host,
                RouteMetadataV1::TerminalSnapshotChunk {
                    snapshot_id,
                    target_client_id,
                    chunk_index,
                    plaintext_len,
                },
            ) => Ok(self.relay_snapshot_chunk(
                *snapshot_id,
                *target_client_id,
                *chunk_index,
                *plaintext_len,
                frame,
            )),
            (
                SenderId::Host,
                RouteMetadataV1::TerminalSnapshotFinish {
                    snapshot_id,
                    target_client_id,
                    total_chunks,
                },
            ) => Ok(self.relay_snapshot_finish(
                *snapshot_id,
                *target_client_id,
                *total_chunks,
                frame,
            )),
            (
                SenderId::Joiner(client_id),
                RouteMetadataV1::TerminalSnapshotAck {
                    snapshot_id,
                    base_terminal_seq,
                },
            ) => self.relay_snapshot_ack(client_id, *snapshot_id, *base_terminal_seq, frame, now),
            (SenderId::Joiner(client_id), RouteMetadataV1::ViewerInput { .. }) => {
                self.relay_viewer_input(client_id, frame, now)
            }
            (
                SenderId::Host,
                RouteMetadataV1::ExecutionRequest { target_client_id }
                | RouteMetadataV1::CapabilityRequest { target_client_id },
            ) => self.relay_execution_request(*target_client_id, frame, now),
            (
                SenderId::Joiner(client_id),
                RouteMetadataV1::ExecutionCapabilities
                | RouteMetadataV1::ExecutionEvent
                | RouteMetadataV1::CapabilityEvent,
            ) => self.relay_execution_event(client_id, frame, now),
            (SenderId::Joiner(client_id), RouteMetadataV1::TranscriptRequest) => {
                self.relay_transcript_request(client_id, frame, now)
            }
            (SenderId::Host, RouteMetadataV1::TranscriptResponse { target_client_id }) => {
                Ok(self.relay_transcript_response(*target_client_id, frame, now))
            }
            _ => Err(RelayFailure::fatal(ProtocolErrorCode::InvalidRole)),
        }
    }

    /// A Session Connect transcript request (ADR-0287). Stateless: unlike a
    /// file fetch it holds no transfer slot. It reads no more than input
    /// could make the Agent print, so it needs input to be allowed.
    fn relay_transcript_request(
        &mut self,
        client_id: ClientId,
        frame: RelayFrame,
        now: Instant,
    ) -> Result<RelayOutcome, RelayFailure> {
        let joiner = self
            .joiners
            .get_mut(&client_id)
            .ok_or_else(|| RelayFailure::fatal(ProtocolErrorCode::InvalidRole))?;
        if !matches!(joiner.relay, JoinerRelayState::Active(_)) {
            return Err(RelayFailure::fatal(ProtocolErrorCode::InvalidRole));
        }
        if !self.allow_input {
            return Err(RelayFailure::recoverable(ProtocolErrorCode::InputDisabled));
        }
        joiner.last_activity_at = now;
        Ok(RelayOutcome {
            deliveries: vec![RelayDelivery::Binary {
                connection_id: self.host_connection_id,
                frame,
                direction: RelayDirection::JoinerToHost,
                traffic: Arc::clone(&self.traffic),
                priority: RelayPriority::Normal,
                overflow: RelayOverflowPolicy::RejectSource {
                    source_connection_id: joiner.connection_id,
                },
            }],
            ..RelayOutcome::default()
        })
    }

    /// The host's answer to one transcript request, for the joiner that
    /// asked. A joiner that left or is rejoining while the host read is gone;
    /// its answer is dropped without failing the host.
    fn relay_transcript_response(
        &mut self,
        target_client_id: ClientId,
        frame: RelayFrame,
        now: Instant,
    ) -> RelayOutcome {
        let Some(joiner) = self
            .joiners
            .get_mut(&target_client_id)
            .filter(|joiner| matches!(joiner.relay, JoinerRelayState::Active(_)))
        else {
            return RelayOutcome::default();
        };
        joiner.last_activity_at = now;
        RelayOutcome {
            deliveries: vec![RelayDelivery::Binary {
                connection_id: joiner.connection_id,
                frame,
                direction: RelayDirection::HostToJoiner,
                traffic: Arc::clone(&self.traffic),
                // Ranges are up to 64 KiB; terminal output goes first.
                priority: RelayPriority::Bulk,
                overflow: RelayOverflowPolicy::DisconnectSlowConsumer,
            }],
            ..RelayOutcome::default()
        }
    }

    fn relay_execution_request(
        &mut self,
        target_client_id: ClientId,
        frame: RelayFrame,
        now: Instant,
    ) -> Result<RelayOutcome, RelayFailure> {
        self.last_activity_at = now;
        let joiner = self
            .joiners
            .get_mut(&target_client_id)
            .ok_or_else(|| RelayFailure::fatal(ProtocolErrorCode::UnknownRoom))?;
        if !matches!(joiner.relay, JoinerRelayState::Active(_)) {
            return Err(RelayFailure::fatal(ProtocolErrorCode::InvalidRole));
        }
        joiner.last_activity_at = now;
        Ok(RelayOutcome {
            deliveries: vec![RelayDelivery::Binary {
                connection_id: joiner.connection_id,
                frame,
                direction: RelayDirection::HostToJoiner,
                traffic: Arc::clone(&self.traffic),
                priority: RelayPriority::Normal,
                overflow: RelayOverflowPolicy::DisconnectSlowConsumer,
            }],
            ..RelayOutcome::default()
        })
    }

    fn relay_execution_event(
        &mut self,
        client_id: ClientId,
        frame: RelayFrame,
        now: Instant,
    ) -> Result<RelayOutcome, RelayFailure> {
        self.last_activity_at = now;
        let joiner = self
            .joiners
            .get_mut(&client_id)
            .ok_or_else(|| RelayFailure::fatal(ProtocolErrorCode::InvalidRole))?;
        if !matches!(joiner.relay, JoinerRelayState::Active(_)) {
            return Err(RelayFailure::fatal(ProtocolErrorCode::InvalidRole));
        }
        joiner.last_activity_at = now;
        Ok(RelayOutcome {
            deliveries: vec![RelayDelivery::Binary {
                connection_id: self.host_connection_id,
                frame,
                direction: RelayDirection::JoinerToHost,
                traffic: Arc::clone(&self.traffic),
                priority: RelayPriority::Normal,
                overflow: RelayOverflowPolicy::CloseRoom {
                    host_connection_id: self.host_connection_id,
                    sid: self.sid,
                },
            }],
            ..RelayOutcome::default()
        })
    }

    fn route_attachment(
        &mut self,
        sender: SenderId,
        metadata: &RouteMetadataV1,
        frame: RelayFrame,
        now: Instant,
    ) -> Result<RelayOutcome, RelayFailure> {
        self.last_activity_at = now;
        match sender {
            SenderId::Host => self.route_host_attachment(metadata, frame, now),
            SenderId::Joiner(client_id) => {
                self.route_joiner_attachment(client_id, metadata, frame, now)
            }
        }
    }

    fn route_host_attachment(
        &mut self,
        metadata: &RouteMetadataV1,
        frame: RelayFrame,
        now: Instant,
    ) -> Result<RelayOutcome, RelayFailure> {
        match metadata {
            RouteMetadataV1::FileFetchResponse {
                transfer_id,
                client_id,
                declared_size,
            } => Ok(self.relay_file_fetch_response(
                *client_id,
                *transfer_id,
                *declared_size,
                frame,
                now,
            )),
            RouteMetadataV1::AttachmentAck {
                transfer_id,
                client_id,
                next_chunk_index,
                credit_chunks,
            } => Ok(self.relay_attachment_ack(
                AttachmentAckRoute {
                    client_id: *client_id,
                    direction: AttachmentTransferDirection::JoinerToHost,
                    transfer_id: *transfer_id,
                    next_chunk_index: *next_chunk_index,
                    credit_chunks: *credit_chunks,
                },
                frame,
                now,
            )),
            RouteMetadataV1::AttachmentResult {
                transfer_id,
                client_id,
            } => Ok(self.relay_attachment_result(
                *client_id,
                AttachmentTransferDirection::JoinerToHost,
                *transfer_id,
                frame,
                now,
            )),
            RouteMetadataV1::AttachmentChunk {
                transfer_id,
                client_id,
                chunk_index,
                plaintext_len,
            } => self.relay_attachment_chunk(
                AttachmentChunkRoute {
                    client_id: *client_id,
                    direction: AttachmentTransferDirection::HostToJoiner,
                    transfer_id: *transfer_id,
                    chunk_index: *chunk_index,
                    plaintext_len: *plaintext_len,
                },
                frame,
                now,
            ),
            RouteMetadataV1::AttachmentFinish {
                transfer_id,
                client_id,
            } => self.relay_attachment_finish(
                *client_id,
                AttachmentTransferDirection::HostToJoiner,
                *transfer_id,
                frame,
                now,
            ),
            _ => Err(RelayFailure::fatal(ProtocolErrorCode::InvalidRole)),
        }
    }

    fn route_joiner_attachment(
        &mut self,
        client_id: ClientId,
        metadata: &RouteMetadataV1,
        frame: RelayFrame,
        now: Instant,
    ) -> Result<RelayOutcome, RelayFailure> {
        match metadata {
            RouteMetadataV1::FileFetchRequest { transfer_id } => {
                self.relay_file_fetch_request(client_id, *transfer_id, frame, now)
            }
            RouteMetadataV1::AttachmentOffer {
                transfer_id,
                declared_size,
            } => self.relay_attachment_offer(client_id, *transfer_id, *declared_size, frame, now),
            RouteMetadataV1::AttachmentChunk {
                transfer_id,
                client_id: associated_client_id,
                chunk_index,
                plaintext_len,
            } if client_id == *associated_client_id => self.relay_attachment_chunk(
                AttachmentChunkRoute {
                    client_id,
                    direction: AttachmentTransferDirection::JoinerToHost,
                    transfer_id: *transfer_id,
                    chunk_index: *chunk_index,
                    plaintext_len: *plaintext_len,
                },
                frame,
                now,
            ),
            RouteMetadataV1::AttachmentFinish {
                transfer_id,
                client_id: associated_client_id,
            } if client_id == *associated_client_id => self.relay_attachment_finish(
                client_id,
                AttachmentTransferDirection::JoinerToHost,
                *transfer_id,
                frame,
                now,
            ),
            RouteMetadataV1::AttachmentAck {
                transfer_id,
                client_id: associated_client_id,
                next_chunk_index,
                credit_chunks,
            } if client_id == *associated_client_id => Ok(self.relay_attachment_ack(
                AttachmentAckRoute {
                    client_id,
                    direction: AttachmentTransferDirection::HostToJoiner,
                    transfer_id: *transfer_id,
                    next_chunk_index: *next_chunk_index,
                    credit_chunks: *credit_chunks,
                },
                frame,
                now,
            )),
            RouteMetadataV1::AttachmentResult {
                transfer_id,
                client_id: associated_client_id,
            } if client_id == *associated_client_id => Ok(self.relay_attachment_result(
                client_id,
                AttachmentTransferDirection::HostToJoiner,
                *transfer_id,
                frame,
                now,
            )),
            _ => Err(RelayFailure::fatal(ProtocolErrorCode::InvalidRole)),
        }
    }

    fn relay_session_info(&self, frame: &RelayFrame) -> RelayOutcome {
        RelayOutcome {
            deliveries: self
                .joiners
                .values()
                .map(|joiner| RelayDelivery::Binary {
                    connection_id: joiner.connection_id,
                    frame: RelayFrame::clone(frame),
                    direction: RelayDirection::HostToJoiner,
                    traffic: Arc::clone(&self.traffic),
                    priority: RelayPriority::Normal,
                    overflow: RelayOverflowPolicy::DisconnectSlowConsumer,
                })
                .collect(),
            ..RelayOutcome::default()
        }
    }

    fn relay_terminal_event(
        &mut self,
        terminal_seq: TerminalSeq,
        kind: TerminalEventKind,
        frame: &RelayFrame,
    ) -> Result<RelayOutcome, RelayFailure> {
        let expected = self
            .last_terminal_seq
            .checked_next()
            .map_err(|_| RelayFailure::fatal(ProtocolErrorCode::InvalidSequence))?;
        if terminal_seq != expected {
            return Err(RelayFailure::fatal(ProtocolErrorCode::InvalidSequence));
        }

        let event = SequencedTerminalEvent::new(terminal_seq, kind);
        let mut outcome = RelayOutcome::default();
        for joiner in self.joiners.values_mut() {
            let bootstrap_failed = match &mut joiner.relay {
                JoinerRelayState::Bootstrapping(bootstrap) => {
                    match bootstrap
                        .window
                        .push(event, frame.len(), RelayFrame::clone(frame))
                    {
                        Ok(()) => false,
                        Err(BootstrapError::BufferOverflow { .. } | BootstrapError::Failed(_)) => {
                            true
                        }
                        Err(
                            BootstrapError::TerminalSequence(_)
                            | BootstrapError::InvalidSnapshotBoundary { .. }
                            | BootstrapError::CatchUpPending { .. },
                        ) => {
                            return Err(RelayFailure::fatal(ProtocolErrorCode::InternalError));
                        }
                    }
                }
                JoinerRelayState::CatchingUp(stream) | JoinerRelayState::Active(stream) => {
                    stream
                        .accept(event)
                        .map_err(|_| RelayFailure::fatal(ProtocolErrorCode::InternalError))?;
                    outcome.deliveries.push(RelayDelivery::Binary {
                        connection_id: joiner.connection_id,
                        frame: RelayFrame::clone(frame),
                        direction: RelayDirection::HostToJoiner,
                        traffic: Arc::clone(&self.traffic),
                        priority: RelayPriority::Normal,
                        overflow: RelayOverflowPolicy::DisconnectSlowConsumer,
                    });
                    false
                }
                JoinerRelayState::Failed => true,
            };
            if bootstrap_failed {
                joiner.relay = JoinerRelayState::Failed;
                outcome.disconnects.push(RelayDisconnect {
                    connection_id: joiner.connection_id,
                    code: ProtocolErrorCode::BootstrapOverflow,
                });
            }
        }
        self.last_terminal_seq = terminal_seq;
        Ok(outcome)
    }

    fn relay_snapshot_begin(
        &mut self,
        snapshot_id: SnapshotId,
        client_id: ClientId,
        base_terminal_seq: TerminalSeq,
        compressed_size: u64,
        frame: RelayFrame,
    ) -> RelayOutcome {
        let Some(joiner) = self.joiners.get_mut(&client_id) else {
            return RelayOutcome {
                responses: vec![(self.host_connection_id, ProtocolErrorCode::UnknownRoom)],
                ..RelayOutcome::default()
            };
        };
        let JoinerRelayState::Bootstrapping(bootstrap) = &mut joiner.relay else {
            return RelayOutcome {
                responses: vec![(self.host_connection_id, ProtocolErrorCode::SnapshotInvalid)],
                ..RelayOutcome::default()
            };
        };
        if bootstrap.snapshot.is_some()
            || base_terminal_seq < bootstrap.window.initial_terminal_seq()
            || base_terminal_seq > bootstrap.window.last_terminal_seq()
        {
            return fail_bootstrap(
                self.host_connection_id,
                joiner,
                ProtocolErrorCode::SnapshotInvalid,
            );
        }
        bootstrap.snapshot = Some(SnapshotRelayState {
            snapshot_id,
            base_terminal_seq,
            compressed_size,
            received_bytes: 0,
            next_chunk_index: 0,
            finished: false,
        });
        single_joiner_delivery(joiner.connection_id, frame, Arc::clone(&self.traffic))
    }

    fn relay_snapshot_chunk(
        &mut self,
        snapshot_id: SnapshotId,
        client_id: ClientId,
        chunk_index: u32,
        plaintext_len: u32,
        frame: RelayFrame,
    ) -> RelayOutcome {
        let Some(joiner) = self.joiners.get_mut(&client_id) else {
            return RelayOutcome {
                responses: vec![(self.host_connection_id, ProtocolErrorCode::UnknownRoom)],
                ..RelayOutcome::default()
            };
        };
        let valid = if let JoinerRelayState::Bootstrapping(bootstrap) = &mut joiner.relay {
            if let Some(snapshot) = bootstrap.snapshot.as_mut() {
                let next_bytes = snapshot
                    .received_bytes
                    .checked_add(u64::from(plaintext_len));
                if snapshot.snapshot_id == snapshot_id
                    && !snapshot.finished
                    && snapshot.next_chunk_index == chunk_index
                    && next_bytes.is_some_and(|bytes| bytes <= snapshot.compressed_size)
                {
                    snapshot.received_bytes = next_bytes.unwrap_or(snapshot.received_bytes);
                    if let Some(next_chunk_index) = snapshot.next_chunk_index.checked_add(1) {
                        snapshot.next_chunk_index = next_chunk_index;
                        true
                    } else {
                        false
                    }
                } else {
                    false
                }
            } else {
                false
            }
        } else {
            return RelayOutcome {
                responses: vec![(self.host_connection_id, ProtocolErrorCode::SnapshotInvalid)],
                ..RelayOutcome::default()
            };
        };
        if !valid {
            return fail_bootstrap(
                self.host_connection_id,
                joiner,
                ProtocolErrorCode::SnapshotInvalid,
            );
        }
        single_joiner_delivery(joiner.connection_id, frame, Arc::clone(&self.traffic))
    }

    fn relay_snapshot_finish(
        &mut self,
        snapshot_id: SnapshotId,
        client_id: ClientId,
        total_chunks: u32,
        frame: RelayFrame,
    ) -> RelayOutcome {
        let Some(joiner) = self.joiners.get_mut(&client_id) else {
            return RelayOutcome {
                responses: vec![(self.host_connection_id, ProtocolErrorCode::UnknownRoom)],
                ..RelayOutcome::default()
            };
        };
        let valid = if let JoinerRelayState::Bootstrapping(bootstrap) = &mut joiner.relay {
            if let Some(snapshot) = bootstrap.snapshot.as_mut() {
                if snapshot.snapshot_id == snapshot_id
                    && !snapshot.finished
                    && snapshot.next_chunk_index == total_chunks
                    && snapshot.received_bytes == snapshot.compressed_size
                {
                    snapshot.finished = true;
                    true
                } else {
                    false
                }
            } else {
                false
            }
        } else {
            return RelayOutcome {
                responses: vec![(self.host_connection_id, ProtocolErrorCode::SnapshotInvalid)],
                ..RelayOutcome::default()
            };
        };
        if !valid {
            return fail_bootstrap(
                self.host_connection_id,
                joiner,
                ProtocolErrorCode::SnapshotInvalid,
            );
        }
        single_joiner_delivery(joiner.connection_id, frame, Arc::clone(&self.traffic))
    }

    fn relay_snapshot_ack(
        &mut self,
        client_id: ClientId,
        snapshot_id: SnapshotId,
        base_terminal_seq: TerminalSeq,
        frame: RelayFrame,
        now: Instant,
    ) -> Result<RelayOutcome, RelayFailure> {
        let joiner = self
            .joiners
            .get_mut(&client_id)
            .ok_or_else(|| RelayFailure::fatal(ProtocolErrorCode::InvalidRole))?;
        let valid = matches!(
            &joiner.relay,
            JoinerRelayState::Bootstrapping(JoinerBootstrapState {
                snapshot: Some(snapshot),
                ..
            }) if snapshot.snapshot_id == snapshot_id
                && snapshot.base_terminal_seq == base_terminal_seq
                && snapshot.finished
        );
        if !valid {
            return Err(RelayFailure::fatal(ProtocolErrorCode::SnapshotInvalid));
        }

        let state = std::mem::replace(&mut joiner.relay, JoinerRelayState::Failed);
        let JoinerRelayState::Bootstrapping(bootstrap) = state else {
            return Err(RelayFailure::fatal(ProtocolErrorCode::InternalError));
        };
        let mut catch_up = bootstrap
            .window
            .acknowledge_snapshot(SnapshotBoundary::new(base_terminal_seq))
            .map_err(|_| RelayFailure::fatal(ProtocolErrorCode::SnapshotInvalid))?;
        let mut catch_up_frames = Vec::with_capacity(catch_up.pending_frames());
        while let Some(buffered) = catch_up.pop_next() {
            let (_, _, buffered_frame) = buffered.into_parts();
            catch_up_frames.push(buffered_frame);
        }
        let active = catch_up
            .finish()
            .map_err(|_| RelayFailure::fatal(ProtocolErrorCode::InternalError))?;
        joiner.relay = JoinerRelayState::CatchingUp(active);
        joiner.last_activity_at = now;

        let mut deliveries = Vec::with_capacity(catch_up_frames.len() + 2);
        deliveries.push(RelayDelivery::Binary {
            connection_id: self.host_connection_id,
            frame,
            direction: RelayDirection::JoinerToHost,
            traffic: Arc::clone(&self.traffic),
            priority: RelayPriority::Normal,
            overflow: RelayOverflowPolicy::CloseRoom {
                host_connection_id: self.host_connection_id,
                sid: self.sid,
            },
        });
        deliveries.extend(catch_up_frames.into_iter().map(|catch_up_frame| {
            RelayDelivery::Binary {
                connection_id: joiner.connection_id,
                frame: catch_up_frame,
                direction: RelayDirection::HostToJoiner,
                traffic: Arc::clone(&self.traffic),
                priority: RelayPriority::Normal,
                overflow: RelayOverflowPolicy::DisconnectSlowConsumer,
            }
        }));
        deliveries.push(RelayDelivery::Activate {
            connection_id: joiner.connection_id,
            sid: self.sid,
            client_id,
        });
        Ok(RelayOutcome {
            deliveries,
            ..RelayOutcome::default()
        })
    }

    fn relay_viewer_input(
        &mut self,
        client_id: ClientId,
        frame: RelayFrame,
        now: Instant,
    ) -> Result<RelayOutcome, RelayFailure> {
        let joiner = self
            .joiners
            .get_mut(&client_id)
            .ok_or_else(|| RelayFailure::fatal(ProtocolErrorCode::InvalidRole))?;
        if !matches!(joiner.relay, JoinerRelayState::Active(_)) {
            return Err(RelayFailure::fatal(ProtocolErrorCode::InvalidRole));
        }
        if !self.allow_input {
            return Err(RelayFailure::recoverable(ProtocolErrorCode::InputDisabled));
        }
        joiner.last_activity_at = now;
        Ok(RelayOutcome {
            deliveries: vec![RelayDelivery::Binary {
                connection_id: self.host_connection_id,
                frame,
                direction: RelayDirection::JoinerToHost,
                traffic: Arc::clone(&self.traffic),
                priority: RelayPriority::Normal,
                overflow: RelayOverflowPolicy::RejectSource {
                    source_connection_id: joiner.connection_id,
                },
            }],
            ..RelayOutcome::default()
        })
    }

    fn relay_file_fetch_request(
        &mut self,
        client_id: ClientId,
        transfer_id: TransferId,
        frame: RelayFrame,
        now: Instant,
    ) -> Result<RelayOutcome, RelayFailure> {
        let joiner = self
            .joiners
            .get_mut(&client_id)
            .ok_or_else(|| RelayFailure::fatal(ProtocolErrorCode::InvalidRole))?;
        if !matches!(joiner.relay, JoinerRelayState::Active(_)) {
            return Err(RelayFailure::fatal(ProtocolErrorCode::InvalidRole));
        }
        if joiner.attachment.is_some() {
            return Ok(attachment_response(
                joiner.connection_id,
                ProtocolErrorCode::AttachmentInFlight,
            ));
        }

        joiner.attachment = Some(AttachmentTransferState {
            transfer_id,
            direction: AttachmentTransferDirection::HostToJoiner,
            phase: AttachmentTransferPhase::FetchRequested,
            started_at: now,
            last_activity_at: now,
            declared_size: None,
            bytes_seen: 0,
            next_chunk_index: 0,
            acknowledged_through: 0,
            credit_end_exclusive: 0,
        });
        joiner.last_activity_at = now;
        Ok(RelayOutcome {
            deliveries: vec![RelayDelivery::Binary {
                connection_id: self.host_connection_id,
                frame,
                direction: RelayDirection::JoinerToHost,
                traffic: Arc::clone(&self.traffic),
                priority: RelayPriority::Normal,
                overflow: RelayOverflowPolicy::AbortAttachment {
                    sid: self.sid,
                    client_id,
                    transfer_id,
                    source_connection_id: joiner.connection_id,
                    reason: AttachmentAbortReason::HostUnavailable,
                    source_error: ProtocolErrorCode::HostCongested,
                },
            }],
            ..RelayOutcome::default()
        })
    }

    fn relay_file_fetch_response(
        &mut self,
        client_id: ClientId,
        transfer_id: TransferId,
        declared_size: Option<u64>,
        frame: RelayFrame,
        now: Instant,
    ) -> RelayOutcome {
        let Some(joiner) = self.joiners.get_mut(&client_id) else {
            return attachment_response(
                self.host_connection_id,
                ProtocolErrorCode::AttachmentProtocolError,
            );
        };
        let valid_request = joiner.attachment.as_ref().is_some_and(|transfer| {
            transfer.transfer_id == transfer_id
                && transfer.direction == AttachmentTransferDirection::HostToJoiner
                && transfer.phase == AttachmentTransferPhase::FetchRequested
        });
        if !valid_request {
            return attachment_response(
                self.host_connection_id,
                ProtocolErrorCode::AttachmentProtocolError,
            );
        }

        let joiner_connection_id = joiner.connection_id;
        if let Some(declared_size) = declared_size {
            if declared_size > self.attachment_max_bytes {
                return self.abort_attachment_relay(
                    client_id,
                    Some(transfer_id),
                    AttachmentAbortReason::TooLarge,
                    Some((
                        self.host_connection_id,
                        ProtocolErrorCode::AttachmentTooLarge,
                    )),
                    now,
                );
            }
            let Some(transfer) = joiner.attachment.as_mut() else {
                return attachment_response(
                    self.host_connection_id,
                    ProtocolErrorCode::AttachmentProtocolError,
                );
            };
            transfer.phase = AttachmentTransferPhase::Offered;
            transfer.declared_size = Some(declared_size);
            transfer.last_activity_at = now;
            joiner.last_activity_at = now;
            return RelayOutcome {
                deliveries: vec![RelayDelivery::Binary {
                    connection_id: joiner_connection_id,
                    frame,
                    direction: RelayDirection::HostToJoiner,
                    traffic: Arc::clone(&self.traffic),
                    priority: RelayPriority::Normal,
                    overflow: RelayOverflowPolicy::AbortAttachment {
                        sid: self.sid,
                        client_id,
                        transfer_id,
                        source_connection_id: self.host_connection_id,
                        reason: AttachmentAbortReason::ReceiverUnavailable,
                        source_error: ProtocolErrorCode::SlowConsumer,
                    },
                }],
                attachment_started: vec![AttachmentStartedOutcome {
                    sid: self.sid,
                    client_id,
                    transfer_id,
                    declared_size,
                }],
                ..RelayOutcome::default()
            };
        }

        let _rejected = joiner.attachment.take();
        joiner.last_activity_at = now;
        RelayOutcome {
            deliveries: vec![RelayDelivery::Binary {
                connection_id: joiner_connection_id,
                frame,
                direction: RelayDirection::HostToJoiner,
                traffic: Arc::clone(&self.traffic),
                priority: RelayPriority::Normal,
                overflow: RelayOverflowPolicy::DisconnectSlowConsumer,
            }],
            ..RelayOutcome::default()
        }
    }

    fn relay_attachment_offer(
        &mut self,
        client_id: ClientId,
        transfer_id: TransferId,
        declared_size: u64,
        frame: RelayFrame,
        now: Instant,
    ) -> Result<RelayOutcome, RelayFailure> {
        let joiner = self
            .joiners
            .get_mut(&client_id)
            .ok_or_else(|| RelayFailure::fatal(ProtocolErrorCode::InvalidRole))?;
        if !matches!(joiner.relay, JoinerRelayState::Active(_)) {
            return Err(RelayFailure::fatal(ProtocolErrorCode::InvalidRole));
        }
        if joiner.attachment.is_some() {
            return Ok(attachment_response(
                joiner.connection_id,
                ProtocolErrorCode::AttachmentInFlight,
            ));
        }
        if declared_size > self.attachment_max_bytes {
            return Ok(attachment_response(
                joiner.connection_id,
                ProtocolErrorCode::AttachmentTooLarge,
            ));
        }

        joiner.attachment = Some(AttachmentTransferState {
            transfer_id,
            direction: AttachmentTransferDirection::JoinerToHost,
            phase: AttachmentTransferPhase::Offered,
            started_at: now,
            last_activity_at: now,
            declared_size: Some(declared_size),
            bytes_seen: 0,
            next_chunk_index: 0,
            acknowledged_through: 0,
            credit_end_exclusive: 0,
        });
        joiner.last_activity_at = now;
        Ok(RelayOutcome {
            deliveries: vec![RelayDelivery::Binary {
                connection_id: self.host_connection_id,
                frame,
                direction: RelayDirection::JoinerToHost,
                traffic: Arc::clone(&self.traffic),
                priority: RelayPriority::Normal,
                overflow: RelayOverflowPolicy::AbortAttachment {
                    sid: self.sid,
                    client_id,
                    transfer_id,
                    source_connection_id: joiner.connection_id,
                    reason: AttachmentAbortReason::HostUnavailable,
                    source_error: ProtocolErrorCode::HostCongested,
                },
            }],
            attachment_started: vec![AttachmentStartedOutcome {
                sid: self.sid,
                client_id,
                transfer_id,
                declared_size,
            }],
            ..RelayOutcome::default()
        })
    }

    fn relay_attachment_chunk(
        &mut self,
        route: AttachmentChunkRoute,
        frame: RelayFrame,
        now: Instant,
    ) -> Result<RelayOutcome, RelayFailure> {
        let AttachmentChunkRoute {
            client_id,
            direction: expected_direction,
            transfer_id,
            chunk_index,
            plaintext_len,
        } = route;
        let joiner_connection_id = {
            let joiner = self
                .joiners
                .get(&client_id)
                .ok_or_else(|| RelayFailure::fatal(ProtocolErrorCode::InvalidRole))?;
            if !matches!(joiner.relay, JoinerRelayState::Active(_)) {
                return Err(RelayFailure::fatal(ProtocolErrorCode::InvalidRole));
            }
            joiner.connection_id
        };

        let validation = {
            let joiner = self
                .joiners
                .get_mut(&client_id)
                .ok_or_else(|| RelayFailure::fatal(ProtocolErrorCode::InvalidRole))?;
            let Some(transfer) = joiner.attachment.as_mut() else {
                return Ok(attachment_response(
                    joiner.connection_id,
                    ProtocolErrorCode::AttachmentProtocolError,
                ));
            };
            validate_attachment_chunk(
                transfer,
                expected_direction,
                transfer_id,
                chunk_index,
                plaintext_len,
                now,
            )
        };
        if let Err((reason, code)) = validation {
            return Ok(self.abort_attachment_relay(
                client_id,
                None,
                reason,
                Some((joiner_connection_id, code)),
                now,
            ));
        }

        let joiner = self
            .joiners
            .get_mut(&client_id)
            .ok_or_else(|| RelayFailure::fatal(ProtocolErrorCode::InvalidRole))?;
        joiner.last_activity_at = now;
        let (connection_id, direction, source_connection_id, reason, source_error) =
            match expected_direction {
                AttachmentTransferDirection::JoinerToHost => (
                    self.host_connection_id,
                    RelayDirection::JoinerToHost,
                    joiner.connection_id,
                    AttachmentAbortReason::HostUnavailable,
                    ProtocolErrorCode::HostCongested,
                ),
                AttachmentTransferDirection::HostToJoiner => (
                    joiner.connection_id,
                    RelayDirection::HostToJoiner,
                    self.host_connection_id,
                    AttachmentAbortReason::ReceiverUnavailable,
                    ProtocolErrorCode::SlowConsumer,
                ),
            };
        Ok(RelayOutcome {
            deliveries: vec![RelayDelivery::Binary {
                connection_id,
                frame,
                direction,
                traffic: Arc::clone(&self.traffic),
                priority: RelayPriority::Bulk,
                overflow: RelayOverflowPolicy::AbortAttachment {
                    sid: self.sid,
                    client_id,
                    transfer_id,
                    source_connection_id,
                    reason,
                    source_error,
                },
            }],
            ..RelayOutcome::default()
        })
    }

    fn relay_attachment_finish(
        &mut self,
        client_id: ClientId,
        expected_direction: AttachmentTransferDirection,
        transfer_id: TransferId,
        frame: RelayFrame,
        now: Instant,
    ) -> Result<RelayOutcome, RelayFailure> {
        let joiner_connection_id = {
            let joiner = self
                .joiners
                .get(&client_id)
                .ok_or_else(|| RelayFailure::fatal(ProtocolErrorCode::InvalidRole))?;
            if !matches!(joiner.relay, JoinerRelayState::Active(_)) {
                return Err(RelayFailure::fatal(ProtocolErrorCode::InvalidRole));
            }
            joiner.connection_id
        };
        let valid = {
            let joiner = self
                .joiners
                .get_mut(&client_id)
                .ok_or_else(|| RelayFailure::fatal(ProtocolErrorCode::InvalidRole))?;
            let Some(transfer) = joiner.attachment.as_mut() else {
                return Ok(attachment_response(
                    joiner.connection_id,
                    ProtocolErrorCode::AttachmentProtocolError,
                ));
            };
            if transfer.transfer_id != transfer_id
                || transfer.direction != expected_direction
                || transfer.phase != AttachmentTransferPhase::Streaming
                || transfer.declared_size != Some(transfer.bytes_seen)
                || transfer.total_chunks() != Some(transfer.next_chunk_index)
                || transfer.acknowledged_through != transfer.next_chunk_index
            {
                false
            } else {
                transfer.phase = AttachmentTransferPhase::AwaitingResult;
                transfer.last_activity_at = now;
                true
            }
        };
        if !valid {
            return Ok(self.abort_attachment_relay(
                client_id,
                None,
                AttachmentAbortReason::InvalidMetadata,
                Some((
                    joiner_connection_id,
                    ProtocolErrorCode::AttachmentProtocolError,
                )),
                now,
            ));
        }

        let joiner = self
            .joiners
            .get_mut(&client_id)
            .ok_or_else(|| RelayFailure::fatal(ProtocolErrorCode::InvalidRole))?;
        joiner.last_activity_at = now;
        let (connection_id, direction, source_connection_id, reason, source_error) =
            match expected_direction {
                AttachmentTransferDirection::JoinerToHost => (
                    self.host_connection_id,
                    RelayDirection::JoinerToHost,
                    joiner.connection_id,
                    AttachmentAbortReason::HostUnavailable,
                    ProtocolErrorCode::HostCongested,
                ),
                AttachmentTransferDirection::HostToJoiner => (
                    joiner.connection_id,
                    RelayDirection::HostToJoiner,
                    self.host_connection_id,
                    AttachmentAbortReason::ReceiverUnavailable,
                    ProtocolErrorCode::SlowConsumer,
                ),
            };
        Ok(RelayOutcome {
            deliveries: vec![RelayDelivery::Binary {
                connection_id,
                frame,
                direction,
                traffic: Arc::clone(&self.traffic),
                priority: RelayPriority::Normal,
                overflow: RelayOverflowPolicy::AbortAttachment {
                    sid: self.sid,
                    client_id,
                    transfer_id,
                    source_connection_id,
                    reason,
                    source_error,
                },
            }],
            ..RelayOutcome::default()
        })
    }

    fn relay_attachment_ack(
        &mut self,
        route: AttachmentAckRoute,
        frame: RelayFrame,
        now: Instant,
    ) -> RelayOutcome {
        let AttachmentAckRoute {
            client_id,
            direction: expected_direction,
            transfer_id,
            next_chunk_index,
            credit_chunks,
        } = route;
        let Some(joiner) = self.joiners.get_mut(&client_id) else {
            return attachment_response(
                self.host_connection_id,
                ProtocolErrorCode::AttachmentProtocolError,
            );
        };
        let source_connection_id = match expected_direction {
            AttachmentTransferDirection::JoinerToHost => self.host_connection_id,
            AttachmentTransferDirection::HostToJoiner => joiner.connection_id,
        };
        let Some(transfer) = joiner.attachment.as_mut() else {
            return attachment_response(
                source_connection_id,
                ProtocolErrorCode::AttachmentProtocolError,
            );
        };
        let valid = validate_attachment_ack(
            transfer,
            expected_direction,
            transfer_id,
            next_chunk_index,
            credit_chunks,
            self.attachment_credit_chunks,
            now,
        );
        if let Err((reason, code)) = valid {
            return self.abort_attachment_relay(
                client_id,
                None,
                reason,
                Some((source_connection_id, code)),
                now,
            );
        }
        joiner.last_activity_at = now;
        match expected_direction {
            AttachmentTransferDirection::JoinerToHost => {
                single_joiner_delivery(joiner.connection_id, frame, Arc::clone(&self.traffic))
            }
            AttachmentTransferDirection::HostToJoiner => RelayOutcome {
                deliveries: vec![RelayDelivery::Binary {
                    connection_id: self.host_connection_id,
                    frame,
                    direction: RelayDirection::JoinerToHost,
                    traffic: Arc::clone(&self.traffic),
                    priority: RelayPriority::Normal,
                    overflow: RelayOverflowPolicy::AbortAttachment {
                        sid: self.sid,
                        client_id,
                        transfer_id,
                        source_connection_id: joiner.connection_id,
                        reason: AttachmentAbortReason::HostUnavailable,
                        source_error: ProtocolErrorCode::HostCongested,
                    },
                }],
                ..RelayOutcome::default()
            },
        }
    }

    fn relay_attachment_result(
        &mut self,
        client_id: ClientId,
        expected_direction: AttachmentTransferDirection,
        transfer_id: TransferId,
        frame: RelayFrame,
        now: Instant,
    ) -> RelayOutcome {
        let Some(joiner) = self.joiners.get_mut(&client_id) else {
            return attachment_response(
                self.host_connection_id,
                ProtocolErrorCode::AttachmentProtocolError,
            );
        };
        let source_connection_id = match expected_direction {
            AttachmentTransferDirection::JoinerToHost => self.host_connection_id,
            AttachmentTransferDirection::HostToJoiner => joiner.connection_id,
        };
        let valid = joiner.attachment.as_ref().is_some_and(|transfer| {
            transfer.transfer_id == transfer_id
                && transfer.direction == expected_direction
                && transfer.phase == AttachmentTransferPhase::AwaitingResult
        });
        if !valid {
            if joiner.attachment.is_none() {
                return attachment_response(
                    source_connection_id,
                    ProtocolErrorCode::AttachmentProtocolError,
                );
            }
            return self.abort_attachment_relay(
                client_id,
                None,
                AttachmentAbortReason::InvalidMetadata,
                Some((
                    source_connection_id,
                    ProtocolErrorCode::AttachmentProtocolError,
                )),
                now,
            );
        }
        let Some(transfer) = joiner.attachment.take() else {
            return attachment_response(
                self.host_connection_id,
                ProtocolErrorCode::AttachmentProtocolError,
            );
        };
        joiner.last_activity_at = now;
        let declared_size = transfer.declared_size.unwrap_or_default();
        let delivery = match expected_direction {
            AttachmentTransferDirection::JoinerToHost => RelayDelivery::Binary {
                connection_id: joiner.connection_id,
                frame,
                direction: RelayDirection::HostToJoiner,
                traffic: Arc::clone(&self.traffic),
                priority: RelayPriority::Normal,
                overflow: RelayOverflowPolicy::DisconnectSlowConsumer,
            },
            AttachmentTransferDirection::HostToJoiner => RelayDelivery::Binary {
                connection_id: self.host_connection_id,
                frame,
                direction: RelayDirection::JoinerToHost,
                traffic: Arc::clone(&self.traffic),
                priority: RelayPriority::Normal,
                overflow: RelayOverflowPolicy::RejectSource {
                    source_connection_id: joiner.connection_id,
                },
            },
        };
        RelayOutcome {
            deliveries: vec![delivery],
            attachment_completed: vec![AttachmentCompletedOutcome {
                sid: self.sid,
                client_id,
                transfer_id,
                declared_size,
                duration: elapsed_since(now, transfer.started_at),
            }],
            ..RelayOutcome::default()
        }
    }

    fn abort_attachment_relay(
        &mut self,
        client_id: ClientId,
        expected_transfer_id: Option<TransferId>,
        reason: AttachmentAbortReason,
        response: Option<(ConnectionId, ProtocolErrorCode)>,
        now: Instant,
    ) -> RelayOutcome {
        let Some(abort) =
            self.take_attachment_abort(client_id, expected_transfer_id, reason, response, now)
        else {
            return response.map_or_else(RelayOutcome::default, |(connection_id, code)| {
                attachment_response(connection_id, code)
            });
        };
        let responses = abort.response.into_iter().collect();
        RelayOutcome {
            responses,
            attachment_aborts: vec![abort],
            ..RelayOutcome::default()
        }
    }

    fn take_attachment_abort(
        &mut self,
        client_id: ClientId,
        expected_transfer_id: Option<TransferId>,
        reason: AttachmentAbortReason,
        response: Option<(ConnectionId, ProtocolErrorCode)>,
        now: Instant,
    ) -> Option<AttachmentAbortOutcome> {
        let joiner = self.joiners.get_mut(&client_id)?;
        if expected_transfer_id.is_some_and(|expected| {
            joiner
                .attachment
                .as_ref()
                .is_none_or(|transfer| transfer.transfer_id != expected)
        }) {
            return None;
        }
        let transfer = joiner.attachment.take()?;
        joiner.last_activity_at = now;
        self.last_activity_at = now;
        Some(AttachmentAbortOutcome {
            sid: self.sid,
            client_id,
            transfer_id: transfer.transfer_id,
            host_connection_id: self.host_connection_id,
            joiner_connection_id: joiner.connection_id,
            reason,
            response,
            declared_size: transfer.declared_size,
            bytes_seen: transfer.bytes_seen,
            duration: elapsed_since(now, transfer.started_at),
        })
    }
}

fn validate_attachment_chunk(
    transfer: &mut AttachmentTransferState,
    expected_direction: AttachmentTransferDirection,
    transfer_id: TransferId,
    chunk_index: u32,
    plaintext_len: u32,
    now: Instant,
) -> Result<(), (AttachmentAbortReason, ProtocolErrorCode)> {
    if transfer.transfer_id != transfer_id
        || transfer.direction != expected_direction
        || transfer.phase != AttachmentTransferPhase::Streaming
        || chunk_index != transfer.next_chunk_index
    {
        return Err((
            AttachmentAbortReason::InvalidChunk,
            ProtocolErrorCode::AttachmentProtocolError,
        ));
    }
    if chunk_index >= transfer.credit_end_exclusive {
        return Err((
            AttachmentAbortReason::WindowExceeded,
            ProtocolErrorCode::AttachmentWindowExceeded,
        ));
    }
    let Some(declared_size) = transfer.declared_size else {
        return Err((
            AttachmentAbortReason::InvalidMetadata,
            ProtocolErrorCode::AttachmentProtocolError,
        ));
    };
    let remaining = declared_size.saturating_sub(transfer.bytes_seen);
    let chunk_bytes = u64::try_from(BULK_CHUNK_MAX_BYTES).unwrap_or(u64::MAX);
    let expected_len = remaining.min(chunk_bytes);
    if expected_len == 0 || u64::from(plaintext_len) != expected_len {
        return Err((
            AttachmentAbortReason::InvalidChunk,
            ProtocolErrorCode::AttachmentProtocolError,
        ));
    }
    let Some(bytes_seen) = transfer.bytes_seen.checked_add(u64::from(plaintext_len)) else {
        return Err((
            AttachmentAbortReason::TooLarge,
            ProtocolErrorCode::AttachmentTooLarge,
        ));
    };
    if bytes_seen > declared_size || bytes_seen > ATTACHMENT_MAX_BYTES {
        return Err((
            AttachmentAbortReason::TooLarge,
            ProtocolErrorCode::AttachmentTooLarge,
        ));
    }
    let Some(next_chunk_index) = transfer.next_chunk_index.checked_add(1) else {
        return Err((
            AttachmentAbortReason::InvalidChunk,
            ProtocolErrorCode::AttachmentProtocolError,
        ));
    };
    transfer.bytes_seen = bytes_seen;
    transfer.next_chunk_index = next_chunk_index;
    transfer.last_activity_at = now;
    Ok(())
}

fn validate_attachment_ack(
    transfer: &mut AttachmentTransferState,
    expected_direction: AttachmentTransferDirection,
    transfer_id: TransferId,
    next_chunk_index: u32,
    credit_chunks: u32,
    configured_credit_chunks: u32,
    now: Instant,
) -> Result<(), (AttachmentAbortReason, ProtocolErrorCode)> {
    if transfer.transfer_id != transfer_id
        || transfer.direction != expected_direction
        || !matches!(
            transfer.phase,
            AttachmentTransferPhase::Offered | AttachmentTransferPhase::Streaming
        )
        || next_chunk_index < transfer.acknowledged_through
        || next_chunk_index > transfer.next_chunk_index
    {
        return Err((
            AttachmentAbortReason::InvalidMetadata,
            ProtocolErrorCode::AttachmentProtocolError,
        ));
    }
    let Some(total_chunks) = transfer.total_chunks() else {
        return Err((
            AttachmentAbortReason::InvalidMetadata,
            ProtocolErrorCode::AttachmentProtocolError,
        ));
    };
    let Some(credit_end_exclusive) = next_chunk_index.checked_add(credit_chunks) else {
        return Err((
            AttachmentAbortReason::WindowExceeded,
            ProtocolErrorCode::AttachmentWindowExceeded,
        ));
    };
    if credit_chunks > configured_credit_chunks
        || credit_end_exclusive > total_chunks
        || (transfer.phase == AttachmentTransferPhase::Offered
            && total_chunks > 0
            && credit_chunks == 0)
    {
        return Err((
            AttachmentAbortReason::WindowExceeded,
            ProtocolErrorCode::AttachmentWindowExceeded,
        ));
    }
    transfer.phase = AttachmentTransferPhase::Streaming;
    transfer.acknowledged_through = next_chunk_index;
    transfer.credit_end_exclusive = credit_end_exclusive;
    transfer.last_activity_at = now;
    Ok(())
}

fn attachment_total_chunks(declared_size: u64) -> u32 {
    let chunk_bytes = u64::try_from(BULK_CHUNK_MAX_BYTES).unwrap_or(u64::MAX);
    u32::try_from(declared_size.div_ceil(chunk_bytes)).unwrap_or(u32::MAX)
}

fn attachment_response(connection_id: ConnectionId, code: ProtocolErrorCode) -> RelayOutcome {
    RelayOutcome {
        responses: vec![(connection_id, code)],
        ..RelayOutcome::default()
    }
}

fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

fn elapsed_since(now: Instant, started_at: Instant) -> Duration {
    now.checked_duration_since(started_at).unwrap_or_default()
}

fn single_joiner_delivery(
    connection_id: ConnectionId,
    frame: RelayFrame,
    traffic: Arc<RoomTraffic>,
) -> RelayOutcome {
    RelayOutcome {
        deliveries: vec![RelayDelivery::Binary {
            connection_id,
            frame,
            direction: RelayDirection::HostToJoiner,
            traffic,
            priority: RelayPriority::Normal,
            overflow: RelayOverflowPolicy::DisconnectSlowConsumer,
        }],
        ..RelayOutcome::default()
    }
}

fn fail_bootstrap(
    host_connection_id: ConnectionId,
    joiner: &mut JoinerState,
    code: ProtocolErrorCode,
) -> RelayOutcome {
    joiner.relay = JoinerRelayState::Failed;
    RelayOutcome {
        disconnects: vec![RelayDisconnect {
            connection_id: joiner.connection_id,
            code,
        }],
        responses: vec![(host_connection_id, code)],
        ..RelayOutcome::default()
    }
}

/// Successful room creation details.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OpenRoomOutcome {
    pub sid: SessionId,
    pub host_connection_id: ConnectionId,
}

/// Successful Host resume details, including any still-bound Host generation
/// that the authenticated replacement displaced.
#[derive(Debug, PartialEq, Eq)]
pub struct HostResumeOutcome {
    pub sid: SessionId,
    pub host_connection_id: ConnectionId,
    pub displaced: Option<HostSuspendedOutcome>,
}

/// Successful join details required for notifications and presence.
#[derive(Debug, PartialEq, Eq)]
pub struct JoinOutcome {
    pub sid: SessionId,
    pub client_id: ClientId,
    pub host_connection_id: ConnectionId,
    pub member_connections: Vec<ConnectionId>,
    pub presence: Vec<ClientPresence>,
}

/// Joiner departure details required for notifications and presence.
#[derive(Debug, PartialEq, Eq)]
pub struct JoinerLeftOutcome {
    pub sid: SessionId,
    pub client_id: ClientId,
    pub host_connection_id: ConnectionId,
    pub member_connections: Vec<ConnectionId>,
    pub presence: Vec<ClientPresence>,
    pub(crate) attachment_abort: Option<AttachmentAbortOutcome>,
}

/// One complete host-room teardown.
#[derive(Debug, PartialEq, Eq)]
pub struct RoomTeardown {
    pub sid: SessionId,
    pub reason: RoomCloseReason,
    pub host_connection_id: ConnectionId,
    pub joiner_connections: Vec<ConnectionId>,
    pub duration: Duration,
    pub(crate) traffic: RelayTrafficSnapshot,
    pub(crate) attachment_aborts: Vec<AttachmentAbortOutcome>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RoomTrafficStatus {
    pub sid: SessionId,
    pub duration: Duration,
    pub host_suspended: bool,
    pub joiners_connected: usize,
    pub traffic: RelayTrafficSnapshot,
}

/// A transient host disconnect. The room and invite remain resumable while all
/// current viewers are closed so a later join always starts from a fresh
/// authenticated snapshot.
#[derive(Debug, PartialEq, Eq)]
pub struct HostSuspendedOutcome {
    pub sid: SessionId,
    pub host_connection_id: ConnectionId,
    pub joiner_connections: Vec<ConnectionId>,
    pub(crate) attachment_aborts: Vec<AttachmentAbortOutcome>,
}

impl RoomTeardown {
    #[must_use]
    pub fn all_connections(&self) -> Vec<ConnectionId> {
        let mut connections = Vec::with_capacity(self.joiner_connections.len() + 1);
        connections.push(self.host_connection_id);
        connections.extend(self.joiner_connections.iter().copied());
        connections
    }
}

/// Cleanup caused by one WebSocket disconnect.
#[derive(Debug, PartialEq, Eq)]
pub enum DisconnectOutcome {
    None,
    JoinerLeft(JoinerLeftOutcome),
    HostSuspended(HostSuspendedOutcome),
    RoomClosed(RoomTeardown),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RelayOverflowPolicy {
    DisconnectSlowConsumer,
    RejectSource {
        source_connection_id: ConnectionId,
    },
    CloseRoom {
        host_connection_id: ConnectionId,
        sid: SessionId,
    },
    AbortAttachment {
        sid: SessionId,
        client_id: ClientId,
        transfer_id: TransferId,
        source_connection_id: ConnectionId,
        reason: AttachmentAbortReason,
        source_error: ProtocolErrorCode,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RelayPriority {
    Normal,
    Bulk,
}

pub(crate) enum RelayDelivery {
    Binary {
        connection_id: ConnectionId,
        frame: RelayFrame,
        direction: RelayDirection,
        traffic: Arc<RoomTraffic>,
        priority: RelayPriority,
        overflow: RelayOverflowPolicy,
    },
    Activate {
        connection_id: ConnectionId,
        sid: SessionId,
        client_id: ClientId,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RelayDisconnect {
    pub connection_id: ConnectionId,
    pub code: ProtocolErrorCode,
}

#[derive(Default)]
pub(crate) struct RelayOutcome {
    pub deliveries: Vec<RelayDelivery>,
    pub disconnects: Vec<RelayDisconnect>,
    pub responses: Vec<(ConnectionId, ProtocolErrorCode)>,
    pub attachment_started: Vec<AttachmentStartedOutcome>,
    pub attachment_completed: Vec<AttachmentCompletedOutcome>,
    pub attachment_aborts: Vec<AttachmentAbortOutcome>,
}

pub(crate) struct RelayPresence {
    pub sid: SessionId,
    pub member_connections: Vec<ConnectionId>,
    pub clients: Vec<ClientPresence>,
}

pub(crate) struct BootstrapTimeoutOutcome {
    pub connection_id: ConnectionId,
    pub left: JoinerLeftOutcome,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AttachmentStartedOutcome {
    pub sid: SessionId,
    pub client_id: ClientId,
    pub transfer_id: TransferId,
    pub declared_size: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AttachmentCompletedOutcome {
    pub sid: SessionId,
    pub client_id: ClientId,
    pub transfer_id: TransferId,
    pub declared_size: u64,
    pub duration: Duration,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AttachmentAbortOutcome {
    pub sid: SessionId,
    pub client_id: ClientId,
    pub transfer_id: TransferId,
    pub host_connection_id: ConnectionId,
    pub joiner_connection_id: ConnectionId,
    pub reason: AttachmentAbortReason,
    pub response: Option<(ConnectionId, ProtocolErrorCode)>,
    pub declared_size: Option<u64>,
    pub bytes_seen: u64,
    pub duration: Duration,
}

#[derive(Default)]
pub(crate) struct ExpirationOutcome {
    pub room_teardowns: Vec<RoomTeardown>,
    pub bootstrap_timeouts: Vec<BootstrapTimeoutOutcome>,
    pub attachment_timeouts: Vec<AttachmentAbortOutcome>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RelayFailure {
    pub code: ProtocolErrorCode,
    pub close_connection: bool,
}

impl RelayFailure {
    const fn fatal(code: ProtocolErrorCode) -> Self {
        Self {
            code,
            close_connection: true,
        }
    }

    const fn recoverable(code: ProtocolErrorCode) -> Self {
        Self {
            code,
            close_connection: false,
        }
    }
}

fn take_host_suspension(room: &mut RoomState, now: Instant) -> HostSuspendedOutcome {
    room.host_disconnected_at = Some(now);
    room.last_activity_at = now;

    let sid = room.sid;
    let host_connection_id = room.host_connection_id;
    let mut joiners: Vec<_> = std::mem::take(&mut room.joiners).into_iter().collect();
    joiners.sort_unstable_by_key(|(client_id, _)| *client_id);
    let attachment_aborts = joiners
        .iter_mut()
        .filter_map(|(client_id, joiner)| {
            let transfer = joiner.attachment.take()?;
            Some(AttachmentAbortOutcome {
                sid,
                client_id: *client_id,
                transfer_id: transfer.transfer_id,
                host_connection_id,
                joiner_connection_id: joiner.connection_id,
                reason: AttachmentAbortReason::HostUnavailable,
                response: None,
                declared_size: transfer.declared_size,
                bytes_seen: transfer.bytes_seen,
                duration: elapsed_since(now, transfer.started_at),
            })
        })
        .collect();
    let joiner_connections = joiners
        .into_iter()
        .map(|(_, joiner)| joiner.connection_id)
        .collect();
    HostSuspendedOutcome {
        sid,
        host_connection_id,
        joiner_connections,
        attachment_aborts,
    }
}

/// Deterministic, transport-free broker room state.
#[derive(Debug)]
pub struct BrokerCore {
    limits: CoreLimits,
    connections: HashMap<ConnectionId, ConnectionState>,
    rooms: HashMap<SessionId, RoomState>,
}

impl BrokerCore {
    #[must_use]
    pub fn new(limits: CoreLimits) -> Self {
        Self {
            limits,
            connections: HashMap::new(),
            rooms: HashMap::new(),
        }
    }

    /// Admit one unauthenticated WebSocket from `source`.
    ///
    /// # Errors
    ///
    /// Returns a stable protocol code when the global or per-source
    /// connection cap is full or the process-local ID is duplicated.
    pub fn connect(
        &mut self,
        connection_id: ConnectionId,
        source: IpAddr,
        now: Instant,
    ) -> Result<(), ProtocolErrorCode> {
        if self.connections.contains_key(&connection_id) {
            return Err(ProtocolErrorCode::InvalidMessage);
        }
        if self.connections.len() >= self.limits.max_connections
            || self.source_connections_full(source)
        {
            return Err(ProtocolErrorCode::RateLimited);
        }
        self.connections.insert(
            connection_id,
            ConnectionState {
                binding: ConnectionBinding::Unauthenticated,
                connected_at: now,
                source,
            },
        );
        Ok(())
    }

    /// Every room that can outlive a restart, connected or suspended, sorted
    /// by session id (ADR-0254).
    #[must_use]
    pub fn saved_rooms(&self, now: Instant) -> Vec<SavedRoom> {
        let mut rooms: Vec<_> = self
            .rooms
            .values()
            .filter(|room| !room.bridge)
            .map(|room| SavedRoom {
                sid: room.sid,
                opened_by: room.opened_by,
                join_token_digest: room.join_token_digest.0,
                host_resume_token_digest: room.host_resume_token_digest.0,
                invite_generation: room.invite_generation,
                last_terminal_seq: room.last_terminal_seq,
                allow_input: room.allow_input,
                age_ms: millis(elapsed_since(now, room.created_at)),
                host_offline_ms: room
                    .host_disconnected_at
                    .map(|at| millis(elapsed_since(now, at))),
            })
            .collect();
        rooms.sort_unstable_by_key(|room| room.sid);
        rooms
    }

    /// Bring back rooms a previous process saved, each waiting for its host
    /// to resume, and return how many came back (ADR-0254).
    ///
    /// `offline` is how long the broker was down; it counts against the host
    /// reconnect grace, like any other time the host is away. A room whose
    /// host has been away for the whole grace is dropped, as are duplicates
    /// and rooms beyond `max_rooms`.
    pub fn restore_rooms(
        &mut self,
        rooms: Vec<SavedRoom>,
        offline: Duration,
        host_reconnect_grace: Duration,
        now: Instant,
    ) -> usize {
        let mut restored = 0;
        for saved in rooms {
            let away =
                offline.saturating_add(Duration::from_millis(saved.host_offline_ms.unwrap_or(0)));
            if away >= host_reconnect_grace
                || self.rooms.len() >= self.limits.max_rooms
                || self.rooms.contains_key(&saved.sid)
            {
                continue;
            }
            let age = Duration::from_millis(saved.age_ms).saturating_add(offline);
            self.rooms.insert(
                saved.sid,
                RoomState {
                    sid: saved.sid,
                    host_connection_id: RESTORED_HOST,
                    opened_by: saved.opened_by,
                    join_token_digest: JoinTokenDigest(saved.join_token_digest),
                    host_resume_token_digest: HostResumeTokenDigest(saved.host_resume_token_digest),
                    host_disconnected_at: Some(now.checked_sub(away).unwrap_or(now)),
                    invite_generation: saved.invite_generation,
                    last_terminal_seq: saved.last_terminal_seq,
                    created_at: now.checked_sub(age).unwrap_or(now),
                    last_activity_at: now,
                    allow_input: saved.allow_input,
                    bridge: false,
                    attachment_max_bytes: self.limits.attachment_max_bytes,
                    attachment_credit_chunks: self.limits.attachment_credit_chunks,
                    traffic: Arc::new(RoomTraffic::default()),
                    joiners: HashMap::new(),
                    // Replay state starts over: only the host, after proving
                    // its resume token, can send as the host again.
                    sequence_tracker: SequenceTracker::default(),
                },
            );
            restored += 1;
        }
        restored
    }

    /// Whether `source` already holds its share of open sockets.
    #[must_use]
    pub fn source_connections_full(&self, source: IpAddr) -> bool {
        source::is_capped(source)
            && self
                .connections
                .values()
                .filter(|connection| connection.source == source)
                .count()
                >= self.limits.max_connections_per_source
    }

    /// Whether `source` already has its share of rooms, suspended ones
    /// included: a host that disconnects keeps its room for the reconnect
    /// grace, so counting sockets alone would not bound rooms.
    #[must_use]
    pub fn source_rooms_full(&self, source: IpAddr) -> bool {
        source::is_capped(source)
            && self
                .rooms
                .values()
                .filter(|room| room.opened_by == source)
                .count()
                >= self.limits.max_rooms_per_source
    }

    /// Bind an unauthenticated connection as a new room host.
    ///
    /// # Errors
    ///
    /// Returns `invalid_role`, `rate_limited`, or `internal_error` when an
    /// invariant prevents room creation.
    pub fn open_room(
        &mut self,
        connection_id: ConnectionId,
        sid: SessionId,
        join_token_digest: JoinTokenDigest,
        host_resume_token_digest: HostResumeTokenDigest,
        allow_input: bool,
        now: Instant,
    ) -> Result<OpenRoomOutcome, ProtocolErrorCode> {
        self.open_room_with_mode(
            connection_id,
            sid,
            join_token_digest,
            host_resume_token_digest,
            allow_input,
            false,
            now,
        )
    }

    /// Bind an unauthenticated connection as an Agent Bridge room host.
    ///
    /// Bridge rooms have no terminal bootstrap or host-resume lifecycle.
    ///
    /// # Errors
    ///
    /// Returns a stable protocol error when the connection, room capacity, or
    /// generated room identity cannot be admitted.
    pub fn open_bridge_room(
        &mut self,
        connection_id: ConnectionId,
        sid: SessionId,
        join_token_digest: JoinTokenDigest,
        host_resume_token_digest: HostResumeTokenDigest,
        now: Instant,
    ) -> Result<OpenRoomOutcome, ProtocolErrorCode> {
        self.open_room_with_mode(
            connection_id,
            sid,
            join_token_digest,
            host_resume_token_digest,
            false,
            true,
            now,
        )
    }

    #[allow(clippy::too_many_arguments)] // The mode is the only additive room-open policy.
    fn open_room_with_mode(
        &mut self,
        connection_id: ConnectionId,
        sid: SessionId,
        join_token_digest: JoinTokenDigest,
        host_resume_token_digest: HostResumeTokenDigest,
        allow_input: bool,
        bridge: bool,
        now: Instant,
    ) -> Result<OpenRoomOutcome, ProtocolErrorCode> {
        self.require_unauthenticated(connection_id)?;
        let source = self
            .connections
            .get(&connection_id)
            .ok_or(ProtocolErrorCode::InvalidRole)?
            .source;
        if self.rooms.len() >= self.limits.max_rooms || self.source_rooms_full(source) {
            return Err(ProtocolErrorCode::RateLimited);
        }
        if self.rooms.contains_key(&sid) {
            return Err(ProtocolErrorCode::InternalError);
        }

        self.rooms.insert(
            sid,
            RoomState {
                sid,
                host_connection_id: connection_id,
                opened_by: source,
                join_token_digest,
                host_resume_token_digest,
                host_disconnected_at: None,
                invite_generation: 0,
                last_terminal_seq: TerminalSeq::ZERO,
                created_at: now,
                last_activity_at: now,
                allow_input,
                bridge,
                attachment_max_bytes: self.limits.attachment_max_bytes,
                attachment_credit_chunks: self.limits.attachment_credit_chunks,
                traffic: Arc::new(RoomTraffic::default()),
                joiners: HashMap::new(),
                sequence_tracker: SequenceTracker::default(),
            },
        );
        self.connections
            .get_mut(&connection_id)
            .ok_or(ProtocolErrorCode::InvalidRole)?
            .binding = ConnectionBinding::Host { sid };
        Ok(OpenRoomOutcome {
            sid,
            host_connection_id: connection_id,
        })
    }

    /// Authenticate a replacement host WebSocket for a suspended or stale-active room.
    ///
    /// The supplied terminal sequence is an authenticated resume cut. Output
    /// sequenced while the socket was unavailable is intentionally skipped;
    /// every reconnecting viewer receives a fresh semantic snapshot.
    ///
    /// # Errors
    ///
    /// Returns a stable room, resume-token, sequence, identity, or role failure.
    pub fn resume_room(
        &mut self,
        connection_id: ConnectionId,
        sid: SessionId,
        resume_token: &HostResumeToken,
        last_terminal_seq: TerminalSeq,
        now: Instant,
    ) -> Result<HostResumeOutcome, ProtocolErrorCode> {
        self.require_unauthenticated(connection_id)?;
        let (rooms, connections) = (&mut self.rooms, &mut self.connections);
        let room = rooms.get_mut(&sid).ok_or(ProtocolErrorCode::UnknownRoom)?;
        if room.bridge {
            return Err(ProtocolErrorCode::InvalidRole);
        }
        if !room.host_resume_token_digest.verifies(resume_token) {
            return Err(ProtocolErrorCode::AuthenticationFailed);
        }
        if last_terminal_seq < room.last_terminal_seq {
            return Err(ProtocolErrorCode::InvalidSequence);
        }

        let displaced = if room.host_disconnected_at.is_none() {
            let suspended = take_host_suspension(room, now);
            connections.remove(&suspended.host_connection_id);
            for joiner_connection_id in &suspended.joiner_connections {
                connections.remove(joiner_connection_id);
            }
            Some(suspended)
        } else {
            None
        };

        room.host_connection_id = connection_id;
        room.host_disconnected_at = None;
        room.last_terminal_seq = last_terminal_seq;
        room.last_activity_at = now;
        connections
            .get_mut(&connection_id)
            .ok_or(ProtocolErrorCode::InvalidRole)?
            .binding = ConnectionBinding::Host { sid };
        Ok(HostResumeOutcome {
            sid,
            host_connection_id: connection_id,
            displaced,
        })
    }

    /// Authenticate and bind one joining connection.
    ///
    /// # Errors
    ///
    /// Returns a stable room, token, capacity, identity, or role failure.
    pub fn join_room(
        &mut self,
        connection_id: ConnectionId,
        sid: SessionId,
        token: &JoinToken,
        client_id: ClientId,
        now: Instant,
    ) -> Result<JoinOutcome, ProtocolErrorCode> {
        self.join_room_with_mode(connection_id, sid, token, client_id, false, now)
    }

    /// Authenticate the single Client Executor for an Agent Bridge room.
    ///
    /// # Errors
    ///
    /// Returns a stable protocol error when the room, bearer, role, or single
    /// executor capacity is invalid.
    pub fn join_bridge_room(
        &mut self,
        connection_id: ConnectionId,
        sid: SessionId,
        token: &JoinToken,
        client_id: ClientId,
        now: Instant,
    ) -> Result<JoinOutcome, ProtocolErrorCode> {
        self.join_room_with_mode(connection_id, sid, token, client_id, true, now)
    }

    fn join_room_with_mode(
        &mut self,
        connection_id: ConnectionId,
        sid: SessionId,
        token: &JoinToken,
        client_id: ClientId,
        bridge: bool,
        now: Instant,
    ) -> Result<JoinOutcome, ProtocolErrorCode> {
        self.require_unauthenticated(connection_id)?;
        let room = self
            .rooms
            .get_mut(&sid)
            .ok_or(ProtocolErrorCode::UnknownRoom)?;
        if room.bridge != bridge {
            return Err(ProtocolErrorCode::InvalidRole);
        }
        if !room.join_token_digest.verifies(token) {
            return Err(if room.invite_generation == 0 {
                ProtocolErrorCode::InviteInvalid
            } else {
                ProtocolErrorCode::TokenRevoked
            });
        }
        if room.host_disconnected_at.is_some() {
            return Err(ProtocolErrorCode::HostUnavailable);
        }
        if room.joiners.len()
            >= if bridge {
                1
            } else {
                self.limits.max_joiners_per_room
            }
        {
            return Err(ProtocolErrorCode::RateLimited);
        }
        if room.joiners.contains_key(&client_id) {
            return Err(ProtocolErrorCode::InternalError);
        }

        room.joiners.insert(
            client_id,
            JoinerState {
                connection_id,
                joined_at: now,
                last_activity_at: now,
                relay: if bridge {
                    JoinerRelayState::Active(ActiveTerminalStream::from_snapshot_boundary(
                        SnapshotBoundary::new(TerminalSeq::ZERO),
                    ))
                } else {
                    JoinerRelayState::Bootstrapping(JoinerBootstrapState {
                        window: BootstrapWindow::new(
                            room.last_terminal_seq,
                            BootstrapLimits::new(
                                self.limits.bootstrap_max_frames,
                                self.limits.bootstrap_max_bytes,
                            ),
                        ),
                        snapshot: None,
                    })
                },
                attachment: None,
            },
        );
        room.last_activity_at = now;
        let outcome = JoinOutcome {
            sid,
            client_id,
            host_connection_id: room.host_connection_id,
            member_connections: room.member_connections(),
            presence: room.presence(),
        };
        self.connections
            .get_mut(&connection_id)
            .ok_or(ProtocolErrorCode::InvalidRole)?
            .binding = ConnectionBinding::Joiner { sid, client_id };
        Ok(outcome)
    }

    /// Validate that an invite can currently join without binding the
    /// connection or changing room membership/activity.
    ///
    /// # Errors
    ///
    /// Returns the same authoritative room/token errors as [`Self::join_room`].
    pub fn probe_room(
        &self,
        connection_id: ConnectionId,
        sid: SessionId,
        token: &JoinToken,
    ) -> Result<bool, ProtocolErrorCode> {
        self.require_unauthenticated(connection_id)?;
        let room = self.rooms.get(&sid).ok_or(ProtocolErrorCode::UnknownRoom)?;
        if !room.join_token_digest.verifies(token) {
            return Err(if room.invite_generation == 0 {
                ProtocolErrorCode::InviteInvalid
            } else {
                ProtocolErrorCode::TokenRevoked
            });
        }
        if room.host_disconnected_at.is_some() {
            return Err(ProtocolErrorCode::HostUnavailable);
        }
        if room.bridge {
            return Err(ProtocolErrorCode::InvalidRole);
        }
        Ok(room.joiners.len() < self.limits.max_joiners_per_room)
    }

    /// Replace the active bearer generation without affecting current members.
    ///
    /// # Errors
    ///
    /// Returns a stable role, room, or invariant failure.
    pub fn rotate_invite(
        &mut self,
        connection_id: ConnectionId,
        sid: SessionId,
        join_token_digest: JoinTokenDigest,
        now: Instant,
    ) -> Result<(), ProtocolErrorCode> {
        match self.connection_binding(connection_id) {
            Some(ConnectionBinding::Host { sid: bound_sid }) if bound_sid == sid => {}
            Some(ConnectionBinding::Host { .. }) => return Err(ProtocolErrorCode::UnknownRoom),
            _ => return Err(ProtocolErrorCode::InvalidRole),
        }
        let room = self
            .rooms
            .get_mut(&sid)
            .ok_or(ProtocolErrorCode::UnknownRoom)?;
        if room.join_token_digest == join_token_digest {
            return Err(ProtocolErrorCode::InternalError);
        }
        let next_generation = room
            .invite_generation
            .checked_add(1)
            .ok_or(ProtocolErrorCode::InternalError)?;
        room.join_token_digest = join_token_digest;
        room.invite_generation = next_generation;
        room.last_activity_at = now;
        Ok(())
    }

    /// Close a host's own room through the shared teardown path.
    ///
    /// # Errors
    ///
    /// Returns `invalid_role` or `unknown_room` for a mismatched connection.
    pub fn close_room(
        &mut self,
        connection_id: ConnectionId,
        sid: SessionId,
        reason: RoomCloseReason,
        now: Instant,
    ) -> Result<RoomTeardown, ProtocolErrorCode> {
        match self.connection_binding(connection_id) {
            Some(ConnectionBinding::Host { sid: bound_sid }) if bound_sid == sid => {}
            Some(ConnectionBinding::Host { .. }) => return Err(ProtocolErrorCode::UnknownRoom),
            _ => return Err(ProtocolErrorCode::InvalidRole),
        }
        self.teardown_room(sid, reason, now)
            .ok_or(ProtocolErrorCode::UnknownRoom)
    }

    pub(crate) fn accept_sealed(
        &mut self,
        connection_id: ConnectionId,
        envelope: &SealedEnvelopeV1,
        frame: RelayFrame,
        now: Instant,
    ) -> Result<RelayOutcome, RelayFailure> {
        let (sid, sender) = match self.connection_binding(connection_id) {
            Some(ConnectionBinding::Host { sid }) => (sid, SenderId::Host),
            Some(ConnectionBinding::Joiner { sid, client_id }) => {
                (sid, SenderId::Joiner(client_id))
            }
            Some(ConnectionBinding::Unauthenticated) | None => {
                return Err(RelayFailure::fatal(ProtocolErrorCode::InvalidRole));
            }
        };
        let room = self
            .rooms
            .get_mut(&sid)
            .ok_or_else(|| RelayFailure::fatal(ProtocolErrorCode::UnknownRoom))?;
        room.sequence_tracker
            .accept_bound(sid, sender, envelope)
            .map_err(|error| relay_envelope_failure(&error))?;
        room.route_sealed(sender, &envelope.metadata, frame, now)
    }

    pub(crate) fn activate_caught_up_joiner(
        &mut self,
        connection_id: ConnectionId,
        sid: SessionId,
        client_id: ClientId,
        now: Instant,
    ) -> Option<RelayPresence> {
        if self.connection_binding(connection_id)
            != Some(ConnectionBinding::Joiner { sid, client_id })
        {
            return None;
        }
        let room = self.rooms.get_mut(&sid)?;
        let joiner = room.joiners.get_mut(&client_id)?;
        if joiner.connection_id != connection_id {
            return None;
        }
        if !matches!(&joiner.relay, JoinerRelayState::CatchingUp(_)) {
            return None;
        }
        let state = std::mem::replace(&mut joiner.relay, JoinerRelayState::Failed);
        let JoinerRelayState::CatchingUp(stream) = state else {
            return None;
        };
        joiner.relay = JoinerRelayState::Active(stream);
        joiner.last_activity_at = now;
        room.last_activity_at = now;
        Some(RelayPresence {
            sid,
            member_connections: room.member_connections(),
            clients: room.presence(),
        })
    }

    pub(crate) fn touch_connection(&mut self, connection_id: ConnectionId, now: Instant) {
        match self.connection_binding(connection_id) {
            Some(ConnectionBinding::Host { sid }) => {
                if let Some(room) = self.rooms.get_mut(&sid) {
                    room.last_activity_at = now;
                }
            }
            Some(ConnectionBinding::Joiner { sid, client_id }) => {
                if let Some(room) = self.rooms.get_mut(&sid) {
                    room.last_activity_at = now;
                    if let Some(joiner) = room.joiners.get_mut(&client_id) {
                        joiner.last_activity_at = now;
                    }
                }
            }
            Some(ConnectionBinding::Unauthenticated) | None => {}
        }
    }

    pub(crate) fn abort_attachment(
        &mut self,
        sid: SessionId,
        client_id: ClientId,
        transfer_id: TransferId,
        reason: AttachmentAbortReason,
        response: Option<(ConnectionId, ProtocolErrorCode)>,
        now: Instant,
    ) -> Option<AttachmentAbortOutcome> {
        self.rooms.get_mut(&sid)?.take_attachment_abort(
            client_id,
            Some(transfer_id),
            reason,
            response,
            now,
        )
    }

    pub(crate) fn abort_host_to_joiner_attachment_for_pressure(
        &mut self,
        connection_id: ConnectionId,
        envelope: &SealedEnvelopeV1,
        now: Instant,
    ) -> Option<AttachmentAbortOutcome> {
        let Some(ConnectionBinding::Host { sid }) = self.connection_binding(connection_id) else {
            return None;
        };
        if envelope.sid != sid || envelope.sender != SenderId::Host {
            return None;
        }
        let (client_id, transfer_id, expected_phase) = match &envelope.metadata {
            RouteMetadataV1::FileFetchResponse {
                client_id,
                transfer_id,
                ..
            } => (
                *client_id,
                *transfer_id,
                AttachmentTransferPhase::FetchRequested,
            ),
            RouteMetadataV1::AttachmentChunk {
                client_id,
                transfer_id,
                ..
            }
            | RouteMetadataV1::AttachmentFinish {
                client_id,
                transfer_id,
            } => (*client_id, *transfer_id, AttachmentTransferPhase::Streaming),
            _ => return None,
        };
        let room = self.rooms.get_mut(&sid)?;
        let active = room
            .joiners
            .get(&client_id)?
            .attachment
            .as_ref()
            .is_some_and(|transfer| {
                transfer.transfer_id == transfer_id
                    && transfer.direction == AttachmentTransferDirection::HostToJoiner
                    && transfer.phase == expected_phase
            });
        if !active {
            return None;
        }
        room.take_attachment_abort(
            client_id,
            Some(transfer_id),
            AttachmentAbortReason::ReceiverUnavailable,
            Some((connection_id, ProtocolErrorCode::SlowConsumer)),
            now,
        )
    }

    pub(crate) fn expire(
        &mut self,
        now: Instant,
        room_idle_timeout: Duration,
        host_reconnect_grace: Duration,
        bootstrap_timeout: Duration,
        attachment_idle_timeout: Duration,
    ) -> ExpirationOutcome {
        let mut suspended_rooms: Vec<_> = self
            .rooms
            .iter()
            .filter_map(|(sid, room)| {
                let disconnected_at = room.host_disconnected_at?;
                deadline_reached(now, disconnected_at, host_reconnect_grace).then_some(*sid)
            })
            .collect();
        suspended_rooms.sort_unstable();
        let mut idle_rooms: Vec<_> = self
            .rooms
            .iter()
            .filter_map(|(sid, room)| {
                (room.host_disconnected_at.is_none()
                    && deadline_reached(now, room.last_activity_at, room_idle_timeout))
                .then_some(*sid)
            })
            .collect();
        idle_rooms.sort_unstable();

        let mut outcome = ExpirationOutcome::default();
        for sid in suspended_rooms {
            if let Some(teardown) =
                self.teardown_room(sid, RoomCloseReason::HostReconnectTimeout, now)
            {
                outcome.room_teardowns.push(teardown);
            }
        }
        for sid in idle_rooms {
            if let Some(teardown) = self.teardown_room(sid, RoomCloseReason::IdleTimeout, now) {
                outcome.room_teardowns.push(teardown);
            }
        }

        let mut timed_out_joiners: Vec<_> = self
            .rooms
            .iter()
            .flat_map(|(sid, room)| {
                room.joiners.iter().filter_map(move |(client_id, joiner)| {
                    (joiner.phase() != JoinerPhase::Active
                        && deadline_reached(now, joiner.joined_at, bootstrap_timeout))
                    .then_some((*sid, *client_id, joiner.connection_id))
                })
            })
            .collect();
        timed_out_joiners.sort_unstable_by_key(|(sid, client_id, _)| (*sid, *client_id));

        for (sid, client_id, connection_id) in timed_out_joiners {
            let Some(room) = self.rooms.get_mut(&sid) else {
                continue;
            };
            if room
                .joiners
                .get(&client_id)
                .is_none_or(|joiner| joiner.connection_id != connection_id)
            {
                continue;
            }
            room.joiners.remove(&client_id);
            room.last_activity_at = now;
            self.connections.remove(&connection_id);
            outcome.bootstrap_timeouts.push(BootstrapTimeoutOutcome {
                connection_id,
                left: JoinerLeftOutcome {
                    sid,
                    client_id,
                    host_connection_id: room.host_connection_id,
                    member_connections: room.member_connections(),
                    presence: room.presence(),
                    attachment_abort: None,
                },
            });
        }

        outcome.attachment_timeouts = self.expire_attachments(now, attachment_idle_timeout);
        outcome
    }

    /// Abort every attachment idle past its deadline (see
    /// [`attachment_deadline`]), in room and client order.
    fn expire_attachments(
        &mut self,
        now: Instant,
        attachment_idle_timeout: Duration,
    ) -> Vec<AttachmentAbortOutcome> {
        let mut timed_out_attachments: Vec<_> = self
            .rooms
            .iter()
            .flat_map(|(sid, room)| {
                room.joiners.iter().filter_map(move |(client_id, joiner)| {
                    joiner.attachment.as_ref().and_then(|transfer| {
                        let timeout = attachment_deadline(transfer.phase, attachment_idle_timeout);
                        deadline_reached(now, transfer.last_activity_at, timeout).then_some((
                            *sid,
                            *client_id,
                            transfer.transfer_id,
                        ))
                    })
                })
            })
            .collect();
        timed_out_attachments.sort_unstable_by_key(|(sid, client_id, _)| (*sid, *client_id));
        let mut aborted = Vec::new();
        for (sid, client_id, transfer_id) in timed_out_attachments {
            let Some(room) = self.rooms.get_mut(&sid) else {
                continue;
            };
            if let Some(abort) = room.take_attachment_abort(
                client_id,
                Some(transfer_id),
                AttachmentAbortReason::Timeout,
                None,
                now,
            ) {
                aborted.push(abort);
            }
        }
        aborted
    }

    /// Remove one disconnected connection and all state it exclusively owns.
    #[must_use]
    pub fn disconnect(&mut self, connection_id: ConnectionId, now: Instant) -> DisconnectOutcome {
        self.disconnect_with_host_reason(connection_id, now, RoomCloseReason::HostDisconnected)
    }

    /// Remove one connection, choosing the room reason if it owns a host room.
    #[must_use]
    pub fn disconnect_with_host_reason(
        &mut self,
        connection_id: ConnectionId,
        now: Instant,
        host_reason: RoomCloseReason,
    ) -> DisconnectOutcome {
        let Some(connection) = self.connections.remove(&connection_id) else {
            return DisconnectOutcome::None;
        };
        match connection.binding {
            ConnectionBinding::Unauthenticated => DisconnectOutcome::None,
            ConnectionBinding::Host { sid } if host_reason == RoomCloseReason::HostDisconnected => {
                if self.rooms.get(&sid).is_some_and(|room| room.bridge) {
                    self.teardown_room(sid, host_reason, now)
                        .map_or(DisconnectOutcome::None, DisconnectOutcome::RoomClosed)
                } else {
                    self.suspend_room(sid, connection_id, now)
                        .map_or(DisconnectOutcome::None, DisconnectOutcome::HostSuspended)
                }
            }
            ConnectionBinding::Host { sid } => self
                .teardown_room(sid, host_reason, now)
                .map_or(DisconnectOutcome::None, DisconnectOutcome::RoomClosed),
            ConnectionBinding::Joiner { sid, client_id } => {
                if self.rooms.get(&sid).is_some_and(|room| room.bridge) {
                    return self
                        .teardown_room(sid, RoomCloseReason::HostDisconnected, now)
                        .map_or(DisconnectOutcome::None, DisconnectOutcome::RoomClosed);
                }
                let Some(room) = self.rooms.get_mut(&sid) else {
                    return DisconnectOutcome::None;
                };
                let abort_reason = room
                    .joiners
                    .get(&client_id)
                    .and_then(|joiner| joiner.attachment.as_ref())
                    .map_or(AttachmentAbortReason::HostUnavailable, |transfer| {
                        match transfer.direction {
                            // Keep the established upload-side reason. For the
                            // reverse flow the joiner is the receiver, so its
                            // departure must not be blamed on the host.
                            AttachmentTransferDirection::JoinerToHost => {
                                AttachmentAbortReason::HostUnavailable
                            }
                            AttachmentTransferDirection::HostToJoiner => {
                                AttachmentAbortReason::ReceiverUnavailable
                            }
                        }
                    });
                let attachment_abort =
                    room.take_attachment_abort(client_id, None, abort_reason, None, now);
                if room.joiners.remove(&client_id).is_none() {
                    return DisconnectOutcome::None;
                }
                room.last_activity_at = now;
                DisconnectOutcome::JoinerLeft(JoinerLeftOutcome {
                    sid,
                    client_id,
                    host_connection_id: room.host_connection_id,
                    member_connections: room.member_connections(),
                    presence: room.presence(),
                    attachment_abort,
                })
            }
        }
    }

    #[must_use]
    pub fn connection_binding(&self, connection_id: ConnectionId) -> Option<ConnectionBinding> {
        self.connections
            .get(&connection_id)
            .map(|connection| connection.binding)
    }

    /// Return the owning Host for a Bridge Executor connection under pressure.
    #[must_use]
    pub fn bridge_host_for_connection(
        &self,
        connection_id: ConnectionId,
    ) -> Option<(SessionId, ConnectionId)> {
        let ConnectionBinding::Joiner { sid, .. } = self.connection_binding(connection_id)? else {
            return None;
        };
        let room = self.rooms.get(&sid)?;
        room.bridge.then_some((sid, room.host_connection_id))
    }

    #[must_use]
    pub fn connected_at(&self, connection_id: ConnectionId) -> Option<Instant> {
        self.connections
            .get(&connection_id)
            .map(|connection| connection.connected_at)
    }

    #[must_use]
    pub fn room(&self, sid: SessionId) -> Option<&RoomState> {
        self.rooms.get(&sid)
    }

    #[must_use]
    pub fn room_count(&self) -> usize {
        self.rooms.len()
    }

    #[must_use]
    pub(crate) fn traffic_statuses(&self, now: Instant) -> Vec<RoomTrafficStatus> {
        let mut statuses: Vec<_> = self
            .rooms
            .values()
            .map(|room| RoomTrafficStatus {
                sid: room.sid,
                duration: elapsed_since(now, room.created_at),
                host_suspended: room.host_disconnected_at.is_some(),
                joiners_connected: room.joiners.len(),
                traffic: room.traffic.snapshot(),
            })
            .collect();
        statuses.sort_unstable_by_key(|status| status.sid);
        statuses
    }

    #[must_use]
    pub fn joiner_count(&self) -> usize {
        self.rooms.values().map(|room| room.joiners.len()).sum()
    }

    #[must_use]
    pub fn attachment_inflight_count(&self) -> usize {
        self.rooms
            .values()
            .flat_map(|room| room.joiners.values())
            .filter(|joiner| joiner.attachment.is_some())
            .count()
    }

    #[must_use]
    pub fn connection_count(&self) -> usize {
        self.connections.len()
    }

    /// Remove every room and unauthenticated connection for broker shutdown.
    ///
    /// Teardowns are returned in stable session-ID order so transport cleanup
    /// and tests do not depend on hash-map iteration order.
    pub fn shutdown(&mut self, now: Instant) -> Vec<RoomTeardown> {
        let mut room_ids: Vec<_> = self.rooms.keys().copied().collect();
        room_ids.sort_unstable();
        let teardowns = room_ids
            .into_iter()
            .filter_map(|sid| self.teardown_room(sid, RoomCloseReason::BrokerShutdown, now))
            .collect();
        self.connections.clear();
        teardowns
    }

    fn require_unauthenticated(
        &self,
        connection_id: ConnectionId,
    ) -> Result<(), ProtocolErrorCode> {
        match self.connection_binding(connection_id) {
            Some(ConnectionBinding::Unauthenticated) => Ok(()),
            _ => Err(ProtocolErrorCode::InvalidRole),
        }
    }

    fn suspend_room(
        &mut self,
        sid: SessionId,
        host_connection_id: ConnectionId,
        now: Instant,
    ) -> Option<HostSuspendedOutcome> {
        let room = self.rooms.get_mut(&sid)?;
        if room.host_connection_id != host_connection_id || room.host_disconnected_at.is_some() {
            return None;
        }
        let suspended = take_host_suspension(room, now);
        for connection_id in &suspended.joiner_connections {
            self.connections.remove(connection_id);
        }
        Some(suspended)
    }

    fn teardown_room(
        &mut self,
        sid: SessionId,
        reason: RoomCloseReason,
        now: Instant,
    ) -> Option<RoomTeardown> {
        let mut room = self.rooms.remove(&sid)?;
        let host_connection_id = room.host_connection_id;
        let attachment_aborts = room
            .joiners
            .iter_mut()
            .filter_map(|(client_id, joiner)| {
                let transfer = joiner.attachment.take()?;
                Some(AttachmentAbortOutcome {
                    sid,
                    client_id: *client_id,
                    transfer_id: transfer.transfer_id,
                    host_connection_id,
                    joiner_connection_id: joiner.connection_id,
                    reason: AttachmentAbortReason::HostUnavailable,
                    response: None,
                    declared_size: transfer.declared_size,
                    bytes_seen: transfer.bytes_seen,
                    duration: elapsed_since(now, transfer.started_at),
                })
            })
            .collect();
        let mut joiners: Vec<_> = room
            .joiners
            .into_iter()
            .map(|(client_id, joiner)| (client_id, joiner.connection_id))
            .collect();
        joiners.sort_unstable_by_key(|(client_id, _)| *client_id);
        let joiner_connections: Vec<_> = joiners
            .into_iter()
            .map(|(_, connection_id)| connection_id)
            .collect();
        self.connections.remove(&room.host_connection_id);
        for connection_id in &joiner_connections {
            self.connections.remove(connection_id);
        }
        Some(RoomTeardown {
            sid,
            reason,
            host_connection_id: room.host_connection_id,
            joiner_connections,
            duration: elapsed_since(now, room.created_at),
            traffic: room.traffic.snapshot(),
            attachment_aborts,
        })
    }
}

/// How long a receiver that has every byte of an attachment may take to file
/// it and answer (ADR-0259). A Live Share host copies an upload on to the SSH
/// host of the shared session before it answers. On 2026-12-01 that took
/// longer than the 30 s idle timeout, so the viewer was told the transfer
/// timed out while its file arrived and its path was typed.
const ATTACHMENT_RESULT_TIMEOUT: Duration = Duration::from_mins(5);

/// The idle timeout that applies to a transfer in `phase`.
fn attachment_deadline(phase: AttachmentTransferPhase, idle_timeout: Duration) -> Duration {
    if phase == AttachmentTransferPhase::AwaitingResult {
        idle_timeout.max(ATTACHMENT_RESULT_TIMEOUT)
    } else {
        idle_timeout
    }
}

fn deadline_reached(now: Instant, started_at: Instant, timeout: Duration) -> bool {
    now.checked_duration_since(started_at)
        .is_some_and(|elapsed| elapsed >= timeout)
}

fn relay_envelope_failure(error: &EnvelopeError) -> RelayFailure {
    let code = match error {
        EnvelopeError::FrameTooLarge => ProtocolErrorCode::FrameTooLarge,
        EnvelopeError::Version(_) => ProtocolErrorCode::ProtocolMismatch,
        EnvelopeError::InvalidSequence => ProtocolErrorCode::InvalidSequence,
        EnvelopeError::WrongRoom => ProtocolErrorCode::UnknownRoom,
        EnvelopeError::WrongSender | EnvelopeError::InvalidSenderRoute => {
            ProtocolErrorCode::InvalidRole
        }
        EnvelopeError::PayloadMetadata(
            muxdock_share_proto::payload::ValidationError::AttachmentTooLarge,
        ) => ProtocolErrorCode::AttachmentTooLarge,
        EnvelopeError::PayloadMetadata(
            muxdock_share_proto::payload::ValidationError::InvalidAttachment,
        ) => ProtocolErrorCode::AttachmentProtocolError,
        EnvelopeError::InvalidPrefix
        | EnvelopeError::InvalidPostcard(_)
        | EnvelopeError::TrailingData
        | EnvelopeError::WrongRecipient
        | EnvelopeError::InvalidEnvelope
        | EnvelopeError::InvalidPayload(_)
        | EnvelopeError::PayloadMetadata(_)
        | EnvelopeError::Crypto(_) => ProtocolErrorCode::InvalidMessage,
    };
    RelayFailure::fatal(code)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::panic, clippy::too_many_lines, clippy::unwrap_used)]

    use super::*;
    use crate::budget::RelayMemoryBudget;
    use bytes::Bytes;
    use muxdock_share_proto::{
        BOOTSTRAP_BUFFER_MAX_BYTES, SNAPSHOT_FORMAT_VERSION,
        execution::{
            CapabilityAdvertisementV1, ExecuteRequestV1, ExecutionCapabilityKindV1,
            ExecutionCapabilityV1, ExecutionEventV1, ExecutionOperationV1,
        },
        ids::{RequestId, RoomKey},
        payload::{
            AgentStatusV1, AttachmentKindV1, AttachmentResultV1, FileFetchKindV1,
            FileFetchResponseV1, SealedPayloadV1, TranscriptReadV1, TranscriptRequestV1,
            TranscriptResponseV1,
        },
        sealed::{self, SealedEnvelopeV1},
    };
    use std::{sync::Arc, time::Duration};

    /// Default source of test connections; it is capped, but `limits()`
    /// lets it reach the global caps.
    const SOURCE: IpAddr = IpAddr::V4(std::net::Ipv4Addr::new(192, 0, 2, 1));

    fn limits() -> CoreLimits {
        CoreLimits {
            max_connections: 8,
            max_rooms: 2,
            max_connections_per_source: 8,
            max_rooms_per_source: 2,
            max_joiners_per_room: 2,
            bootstrap_max_frames: 8,
            bootstrap_max_bytes: 1024 * 1024,
            attachment_max_bytes: ATTACHMENT_MAX_BYTES,
            attachment_credit_chunks: 8,
        }
    }

    fn token(byte: u8) -> JoinToken {
        JoinToken::from_bytes([byte; 32])
    }

    fn resume_token(byte: u8) -> HostResumeToken {
        HostResumeToken::from_bytes([byte; 32])
    }

    fn sid(byte: u8) -> SessionId {
        SessionId::from_bytes([byte; 16])
    }

    fn client(byte: u8) -> ClientId {
        ClientId::from_bytes([byte; 16])
    }

    fn connect(core: &mut BrokerCore, id: u64, now: Instant) -> ConnectionId {
        connect_from(core, id, SOURCE, now)
    }

    fn connect_from(core: &mut BrokerCore, id: u64, source: IpAddr, now: Instant) -> ConnectionId {
        let connection_id = ConnectionId::new(id);
        core.connect(connection_id, source, now).unwrap();
        connection_id
    }

    fn open(
        core: &mut BrokerCore,
        host: ConnectionId,
        sid: SessionId,
        token: &JoinToken,
        now: Instant,
    ) {
        open_with_input(core, host, sid, token, true, now);
    }

    fn open_with_input(
        core: &mut BrokerCore,
        host: ConnectionId,
        sid: SessionId,
        token: &JoinToken,
        allow_input: bool,
        now: Instant,
    ) {
        core.open_room(
            host,
            sid,
            JoinTokenDigest::from_token(token),
            HostResumeTokenDigest::from_token(&resume_token(sid.as_bytes()[0])),
            allow_input,
            now,
        )
        .unwrap();
    }

    fn sealed_frame(
        room_key: &RoomKey,
        sid: SessionId,
        sender: SenderId,
        route_seq: u64,
        metadata: RouteMetadataV1,
        payload: &SealedPayloadV1,
    ) -> (SealedEnvelopeV1, RelayFrame) {
        let budget = Arc::new(RelayMemoryBudget::new(BOOTSTRAP_BUFFER_MAX_BYTES));
        sealed_frame_with_budget(room_key, sid, sender, route_seq, metadata, payload, &budget)
    }

    fn sealed_frame_with_budget(
        room_key: &RoomKey,
        sid: SessionId,
        sender: SenderId,
        route_seq: u64,
        metadata: RouteMetadataV1,
        payload: &SealedPayloadV1,
        budget: &Arc<RelayMemoryBudget>,
    ) -> (SealedEnvelopeV1, RelayFrame) {
        let envelope = sealed::seal(room_key, sid, sender, route_seq, metadata, payload).unwrap();
        let frame =
            RelayFrame::try_new(Bytes::from(sealed::encode(&envelope).unwrap()), budget).unwrap();
        (envelope, frame)
    }

    fn mark_joiner_active(core: &mut BrokerCore, sid: SessionId, client_id: ClientId) {
        let joiner = core
            .rooms
            .get_mut(&sid)
            .unwrap()
            .joiners
            .get_mut(&client_id)
            .unwrap();
        let state = std::mem::replace(&mut joiner.relay, JoinerRelayState::Failed);
        let JoinerRelayState::Bootstrapping(bootstrap) = state else {
            panic!("expected bootstrapping joiner");
        };
        let active = bootstrap
            .window
            .acknowledge_snapshot(SnapshotBoundary::new(TerminalSeq::ZERO))
            .unwrap()
            .finish()
            .unwrap();
        joiner.relay = JoinerRelayState::Active(active);
    }

    fn install_test_transfer(
        core: &mut BrokerCore,
        sid: SessionId,
        client_id: ClientId,
        direction: AttachmentTransferDirection,
        phase: AttachmentTransferPhase,
        now: Instant,
    ) -> TransferId {
        let transfer_id = TransferId::from_bytes([0xD1; 16]);
        core.rooms
            .get_mut(&sid)
            .unwrap()
            .joiners
            .get_mut(&client_id)
            .unwrap()
            .attachment = Some(AttachmentTransferState {
            transfer_id,
            direction,
            phase,
            started_at: now,
            last_activity_at: now,
            declared_size: Some(1),
            bytes_seen: 0,
            next_chunk_index: 0,
            acknowledged_through: 0,
            credit_end_exclusive: 0,
        });
        transfer_id
    }

    fn test_relay_frame() -> RelayFrame {
        let budget = Arc::new(RelayMemoryBudget::new(1024));
        RelayFrame::try_new(Bytes::from_static(b"test"), &budget).unwrap()
    }

    fn relay_failure(result: &Result<RelayOutcome, RelayFailure>, context: &str) -> RelayFailure {
        match result {
            Ok(_) => panic!("{context}: expected relay failure"),
            Err(failure) => *failure,
        }
    }

    #[test]
    fn host_open_binds_one_connection_and_stores_only_token_digest() {
        let now = Instant::now();
        let mut core = BrokerCore::new(limits());
        let host = connect(&mut core, 1, now);
        let bearer = token(0x11);
        open(&mut core, host, sid(1), &bearer, now);

        assert_eq!(
            core.connection_binding(host),
            Some(ConnectionBinding::Host { sid: sid(1) })
        );
        let room = core.room(sid(1)).unwrap();
        assert!(room.join_token_digest().verifies(&bearer));
        assert_ne!(room.join_token_digest().as_bytes(), bearer.expose_secret());
        assert_eq!(
            format!("{:?}", room.join_token_digest()),
            "JoinTokenDigest(<redacted>)"
        );
    }

    #[test]
    fn bound_connection_cannot_open_or_join_again() {
        let now = Instant::now();
        let mut core = BrokerCore::new(limits());
        let host = connect(&mut core, 1, now);
        let bearer = token(1);
        open(&mut core, host, sid(1), &bearer, now);

        assert_eq!(
            core.open_room(
                host,
                sid(2),
                JoinTokenDigest::from_token(&token(2)),
                HostResumeTokenDigest::from_token(&resume_token(2)),
                true,
                now
            ),
            Err(ProtocolErrorCode::InvalidRole)
        );
        assert_eq!(
            core.join_room(host, sid(1), &bearer, client(1), now),
            Err(ProtocolErrorCode::InvalidRole)
        );
    }

    #[test]
    fn join_token_remains_valid_for_the_host_room_lifetime() {
        let now = Instant::now();
        let mut core = BrokerCore::new(limits());
        let host = connect(&mut core, 1, now);
        let wrong_joiner = connect(&mut core, 2, now);
        let late_joiner = connect(&mut core, 3, now);
        let bearer = token(1);
        open(&mut core, host, sid(1), &bearer, now);

        assert_eq!(
            core.join_room(wrong_joiner, sid(1), &token(2), client(1), now),
            Err(ProtocolErrorCode::InviteInvalid)
        );
        core.join_room(
            late_joiner,
            sid(1),
            &bearer,
            client(2),
            now + Duration::from_hours(720),
        )
        .unwrap();
        assert_eq!(
            core.connection_binding(wrong_joiner),
            Some(ConnectionBinding::Unauthenticated)
        );
    }

    #[test]
    fn probe_validates_without_binding_joining_or_touching_room() {
        let now = Instant::now();
        let mut core = BrokerCore::new(limits());
        let host = connect(&mut core, 1, now);
        let probe = connect(&mut core, 2, now);
        let invalid_probe = connect(&mut core, 3, now);
        let missing_probe = connect(&mut core, 4, now);
        let bearer = token(1);
        let room_id = sid(1);
        open(&mut core, host, room_id, &bearer, now);
        let activity_before = core.room(room_id).unwrap().last_activity_at();

        assert!(core.probe_room(probe, room_id, &bearer).unwrap());
        assert_eq!(
            core.probe_room(invalid_probe, room_id, &token(2)),
            Err(ProtocolErrorCode::InviteInvalid)
        );
        assert_eq!(
            core.probe_room(missing_probe, sid(2), &bearer),
            Err(ProtocolErrorCode::UnknownRoom)
        );
        assert_eq!(
            core.connection_binding(probe),
            Some(ConnectionBinding::Unauthenticated)
        );
        assert_eq!(core.room(room_id).unwrap().joiner_count(), 0);
        assert_eq!(
            core.room(room_id).unwrap().last_activity_at(),
            activity_before
        );
    }

    #[test]
    fn probe_reports_a_room_at_joiner_capacity_without_mutation() {
        let now = Instant::now();
        let mut core = BrokerCore::new(CoreLimits {
            max_joiners_per_room: 1,
            ..limits()
        });
        let host = connect(&mut core, 1, now);
        let first = connect(&mut core, 2, now);
        let probe = connect(&mut core, 3, now);
        let bearer = token(1);
        let room_id = sid(1);
        open(&mut core, host, room_id, &bearer, now);
        core.join_room(first, room_id, &bearer, client(1), now)
            .unwrap();
        let activity_before = core.room(room_id).unwrap().last_activity_at();

        assert_eq!(core.probe_room(probe, room_id, &bearer), Ok(false));
        assert_eq!(
            core.connection_binding(probe),
            Some(ConnectionBinding::Unauthenticated)
        );
        assert_eq!(core.room(room_id).unwrap().joiner_count(), 1);
        assert_eq!(
            core.room(room_id).unwrap().last_activity_at(),
            activity_before
        );
    }

    #[test]
    fn invite_rotation_revokes_future_old_token_joins_only() {
        let now = Instant::now();
        let mut core = BrokerCore::new(limits());
        let host = connect(&mut core, 1, now);
        let existing = connect(&mut core, 2, now);
        let revoked_attempt = connect(&mut core, 3, now);
        let current_attempt = connect(&mut core, 4, now);
        let old_token = token(1);
        let new_token = token(2);
        let room_id = sid(1);
        open(&mut core, host, room_id, &old_token, now);
        core.join_room(existing, room_id, &old_token, client(1), now)
            .unwrap();

        core.rotate_invite(
            host,
            room_id,
            JoinTokenDigest::from_token(&new_token),
            now + Duration::from_secs(1),
        )
        .unwrap();

        assert_eq!(
            core.join_room(
                revoked_attempt,
                room_id,
                &old_token,
                client(2),
                now + Duration::from_secs(2),
            ),
            Err(ProtocolErrorCode::TokenRevoked)
        );
        core.join_room(
            current_attempt,
            room_id,
            &new_token,
            client(3),
            now + Duration::from_secs(2),
        )
        .unwrap();
        let room = core.room(room_id).unwrap();
        assert_eq!(room.invite_generation, 1);
        assert!(room.joiner(client(1)).is_some());
        assert!(room.joiner(client(3)).is_some());
        assert_eq!(
            core.connection_binding(existing),
            Some(ConnectionBinding::Joiner {
                sid: room_id,
                client_id: client(1),
            })
        );
    }

    #[test]
    fn join_capacity_is_enforced_without_affecting_existing_members() {
        let now = Instant::now();
        let mut core = BrokerCore::new(CoreLimits {
            max_joiners_per_room: 1,
            ..limits()
        });
        let host = connect(&mut core, 1, now);
        let first = connect(&mut core, 2, now);
        let rejected = connect(&mut core, 3, now);
        let bearer = token(1);
        open(&mut core, host, sid(1), &bearer, now);
        core.join_room(first, sid(1), &bearer, client(1), now)
            .unwrap();

        assert_eq!(
            core.join_room(rejected, sid(1), &bearer, client(2), now),
            Err(ProtocolErrorCode::RateLimited)
        );
        assert_eq!(core.room(sid(1)).unwrap().joiner_count(), 1);
        assert_eq!(
            core.connection_binding(first),
            Some(ConnectionBinding::Joiner {
                sid: sid(1),
                client_id: client(1)
            })
        );
    }

    #[test]
    fn joiner_disconnect_removes_only_that_joiner() {
        let now = Instant::now();
        let mut core = BrokerCore::new(limits());
        let host = connect(&mut core, 1, now);
        let first = connect(&mut core, 2, now);
        let second = connect(&mut core, 3, now);
        let bearer = token(1);
        open(&mut core, host, sid(1), &bearer, now);
        core.join_room(first, sid(1), &bearer, client(1), now)
            .unwrap();
        core.join_room(second, sid(1), &bearer, client(2), now)
            .unwrap();

        let DisconnectOutcome::JoinerLeft(left) =
            core.disconnect(first, now + Duration::from_secs(1))
        else {
            panic!("expected joiner departure");
        };
        assert_eq!(left.client_id, client(1));
        assert_eq!(left.presence.len(), 1);
        assert_eq!(left.presence[0].client_id, client(2));
        assert!(core.room(sid(1)).is_some());
        assert_eq!(core.room(sid(1)).unwrap().joiner_count(), 1);
        assert!(core.connection_binding(host).is_some());
        assert!(core.connection_binding(second).is_some());
    }

    #[test]
    fn host_close_tears_down_room_and_every_bound_connection() {
        let now = Instant::now();
        let mut explicit = BrokerCore::new(limits());
        let host = connect(&mut explicit, 1, now);
        let joiner = connect(&mut explicit, 2, now);
        let bearer = token(1);
        open(&mut explicit, host, sid(1), &bearer, now);
        explicit
            .join_room(joiner, sid(1), &bearer, client(1), now)
            .unwrap();
        let closed = explicit
            .close_room(host, sid(1), RoomCloseReason::HostStopped, now)
            .unwrap();
        assert_eq!(closed.sid, sid(1));
        assert_eq!(closed.host_connection_id, host);
        assert_eq!(closed.joiner_connections, [joiner]);
        assert_eq!(explicit.room_count(), 0);
        assert_eq!(explicit.connection_count(), 0);
    }

    #[test]
    fn host_disconnect_suspends_room_and_authenticated_resume_rebinds_it() {
        let now = Instant::now();
        let mut core = BrokerCore::new(limits());
        let host = connect(&mut core, 1, now);
        let joiner = connect(&mut core, 2, now);
        let bearer = token(1);
        open(&mut core, host, sid(1), &bearer, now);
        core.join_room(joiner, sid(1), &bearer, client(1), now)
            .unwrap();

        let DisconnectOutcome::HostSuspended(suspended) = core.disconnect(host, now) else {
            panic!("expected suspended host room");
        };
        assert_eq!(suspended.joiner_connections, [joiner]);
        assert_eq!(core.room_count(), 1);
        assert_eq!(core.connection_count(), 0);
        assert_eq!(core.room(sid(1)).unwrap().joiner_count(), 0);
        let waiting_joiner = connect(&mut core, 3, now);
        assert_eq!(
            core.join_room(waiting_joiner, sid(1), &bearer, client(2), now),
            Err(ProtocolErrorCode::HostUnavailable)
        );

        let resumed = connect(&mut core, 4, now);
        assert_eq!(
            core.resume_room(resumed, sid(1), &resume_token(9), TerminalSeq::new(17), now,),
            Err(ProtocolErrorCode::AuthenticationFailed)
        );
        core.resume_room(resumed, sid(1), &resume_token(1), TerminalSeq::new(17), now)
            .unwrap();
        assert_eq!(
            core.connection_binding(resumed),
            Some(ConnectionBinding::Host { sid: sid(1) })
        );
        assert_eq!(
            core.room(sid(1)).unwrap().last_terminal_seq(),
            TerminalSeq::new(17)
        );
        assert_eq!(core.room(sid(1)).unwrap().host_disconnected_at(), None);

        assert!(matches!(
            core.disconnect(resumed, now),
            DisconnectOutcome::HostSuspended(_)
        ));
        let rollback = connect(&mut core, 5, now);
        assert_eq!(
            core.resume_room(
                rollback,
                sid(1),
                &resume_token(1),
                TerminalSeq::new(16),
                now,
            ),
            Err(ProtocolErrorCode::InvalidSequence)
        );
        core.resume_room(
            rollback,
            sid(1),
            &resume_token(1),
            TerminalSeq::new(18),
            now,
        )
        .unwrap();
        assert_eq!(
            core.room(sid(1)).unwrap().last_terminal_seq(),
            TerminalSeq::new(18)
        );
    }

    #[test]
    fn authenticated_resume_replaces_stale_active_host_and_evicts_viewers() {
        let now = Instant::now();
        let mut core = BrokerCore::new(limits());
        let host = connect(&mut core, 1, now);
        let joiner = connect(&mut core, 2, now);
        let replacement = connect(&mut core, 3, now);
        let bearer = token(1);
        open(&mut core, host, sid(1), &bearer, now);
        core.join_room(joiner, sid(1), &bearer, client(1), now)
            .unwrap();

        assert_eq!(
            core.resume_room(
                replacement,
                sid(1),
                &resume_token(9),
                TerminalSeq::ZERO,
                now,
            ),
            Err(ProtocolErrorCode::AuthenticationFailed)
        );
        assert_eq!(
            core.connection_binding(host),
            Some(ConnectionBinding::Host { sid: sid(1) })
        );
        assert!(core.connection_binding(joiner).is_some());

        let resumed = core
            .resume_room(
                replacement,
                sid(1),
                &resume_token(1),
                TerminalSeq::new(17),
                now + Duration::from_secs(1),
            )
            .unwrap();
        assert_eq!(resumed.sid, sid(1));
        assert_eq!(resumed.host_connection_id, replacement);
        let Some(displaced) = resumed.displaced else {
            panic!("active Host should be displaced");
        };
        assert_eq!(displaced.host_connection_id, host);
        assert_eq!(displaced.joiner_connections, [joiner]);
        assert_eq!(core.connection_binding(host), None);
        assert_eq!(core.connection_binding(joiner), None);
        assert_eq!(
            core.connection_binding(replacement),
            Some(ConnectionBinding::Host { sid: sid(1) })
        );
        assert_eq!(core.room(sid(1)).unwrap().joiner_count(), 0);
        assert_eq!(core.room(sid(1)).unwrap().host_disconnected_at(), None);
        assert_eq!(
            core.disconnect(host, now + Duration::from_secs(2)),
            DisconnectOutcome::None
        );
        assert_eq!(core.room(sid(1)).unwrap().host_connection_id(), replacement);

        let rejoined = connect(&mut core, 4, now);
        core.join_room(rejoined, sid(1), &bearer, client(2), now)
            .unwrap();
    }

    #[test]
    fn suspended_room_expires_only_after_the_host_reconnect_grace() {
        let now = Instant::now();
        let mut core = BrokerCore::new(limits());
        let host = connect(&mut core, 1, now);
        open(&mut core, host, sid(1), &token(1), now);
        assert!(matches!(
            core.disconnect(host, now),
            DisconnectOutcome::HostSuspended(_)
        ));

        let before = core.expire(
            now + Duration::from_secs(1_799),
            Duration::from_mins(1),
            Duration::from_mins(30),
            Duration::from_secs(15),
            Duration::from_secs(30),
        );
        assert!(before.room_teardowns.is_empty());
        assert_eq!(core.room_count(), 1);

        let expired = core.expire(
            now + Duration::from_mins(30),
            Duration::from_mins(1),
            Duration::from_mins(30),
            Duration::from_secs(15),
            Duration::from_secs(30),
        );
        assert_eq!(expired.room_teardowns.len(), 1);
        assert_eq!(
            expired.room_teardowns[0].reason,
            RoomCloseReason::HostReconnectTimeout
        );
        assert_eq!(core.room_count(), 0);
    }

    #[test]
    fn shutdown_closes_rooms_in_stable_order_and_clears_unauthenticated_connections() {
        let now = Instant::now();
        let mut core = BrokerCore::new(limits());
        let later_host = connect(&mut core, 1, now);
        let earlier_host = connect(&mut core, 2, now);
        let _unauthenticated = connect(&mut core, 3, now);
        open(&mut core, later_host, sid(2), &token(2), now);
        open(&mut core, earlier_host, sid(1), &token(1), now);

        let teardowns = core.shutdown(now + Duration::from_secs(1));

        assert_eq!(
            teardowns
                .iter()
                .map(|teardown| teardown.sid)
                .collect::<Vec<_>>(),
            vec![sid(1), sid(2)]
        );
        assert!(
            teardowns
                .iter()
                .all(|teardown| teardown.reason == RoomCloseReason::BrokerShutdown)
        );
        assert_eq!(core.room_count(), 0);
        assert_eq!(core.connection_count(), 0);
    }

    #[test]
    fn presence_is_deterministic_and_starts_bootstrapping() {
        let now = Instant::now();
        let mut core = BrokerCore::new(limits());
        let host = connect(&mut core, 1, now);
        let later_id = connect(&mut core, 2, now);
        let earlier_id = connect(&mut core, 3, now);
        let bearer = token(1);
        open(&mut core, host, sid(1), &bearer, now);
        core.join_room(later_id, sid(1), &bearer, client(2), now)
            .unwrap();
        let outcome = core
            .join_room(earlier_id, sid(1), &bearer, client(1), now)
            .unwrap();

        assert_eq!(outcome.presence.len(), 2);
        assert_eq!(outcome.presence[0].client_id, client(1));
        assert_eq!(outcome.presence[1].client_id, client(2));
        assert!(
            outcome
                .presence
                .iter()
                .all(|presence| presence.phase == JoinerPhase::Bootstrapping)
        );
        assert_eq!(outcome.member_connections, vec![host, earlier_id, later_id]);
    }

    #[test]
    fn room_and_connection_caps_are_enforced() {
        let now = Instant::now();
        let mut core = BrokerCore::new(CoreLimits {
            max_connections: 2,
            max_rooms: 1,
            max_connections_per_source: 2,
            max_rooms_per_source: 1,
            max_joiners_per_room: 1,
            bootstrap_max_frames: 8,
            bootstrap_max_bytes: 1024 * 1024,
            attachment_max_bytes: ATTACHMENT_MAX_BYTES,
            attachment_credit_chunks: 8,
        });
        let first = connect(&mut core, 1, now);
        let second = connect(&mut core, 2, now);
        assert_eq!(
            core.connect(ConnectionId::new(3), SOURCE, now),
            Err(ProtocolErrorCode::RateLimited)
        );
        open(&mut core, first, sid(1), &token(1), now);
        assert_eq!(
            core.open_room(
                second,
                sid(2),
                JoinTokenDigest::from_token(&token(2)),
                HostResumeTokenDigest::from_token(&resume_token(2)),
                true,
                now
            ),
            Err(ProtocolErrorCode::RateLimited)
        );
    }

    #[test]
    fn one_source_cannot_take_every_connection() {
        let now = Instant::now();
        let mut core = BrokerCore::new(CoreLimits {
            max_connections_per_source: 2,
            ..limits()
        });
        let other = IpAddr::V4(std::net::Ipv4Addr::new(198, 51, 100, 7));
        let first = connect(&mut core, 1, now);
        connect(&mut core, 2, now);
        assert!(core.source_connections_full(SOURCE));
        assert_eq!(
            core.connect(ConnectionId::new(3), SOURCE, now),
            Err(ProtocolErrorCode::RateLimited)
        );
        connect_from(&mut core, 4, other, now);
        assert!(!core.source_connections_full(other));

        let _ = core.disconnect(first, now);
        assert!(!core.source_connections_full(SOURCE));
        connect(&mut core, 5, now);
    }

    #[test]
    fn suspended_rooms_still_count_against_their_source() {
        let now = Instant::now();
        let mut core = BrokerCore::new(CoreLimits {
            max_rooms: 2,
            max_rooms_per_source: 1,
            ..limits()
        });
        let first = connect(&mut core, 1, now);
        open(&mut core, first, sid(1), &token(1), now);
        let DisconnectOutcome::HostSuspended(_) = core.disconnect(first, now) else {
            panic!("the host disconnect must suspend the room");
        };
        assert!(core.source_rooms_full(SOURCE));

        let second = connect(&mut core, 2, now);
        assert_eq!(
            core.open_room(
                second,
                sid(2),
                JoinTokenDigest::from_token(&token(2)),
                HostResumeTokenDigest::from_token(&resume_token(2)),
                true,
                now
            ),
            Err(ProtocolErrorCode::RateLimited)
        );

        let other = IpAddr::V4(std::net::Ipv4Addr::new(198, 51, 100, 7));
        let third = connect_from(&mut core, 3, other, now);
        open(&mut core, third, sid(3), &token(3), now);
    }

    #[test]
    fn loopback_sources_are_not_capped() {
        let now = Instant::now();
        let mut core = BrokerCore::new(CoreLimits {
            max_connections_per_source: 1,
            max_rooms_per_source: 1,
            ..limits()
        });
        let loopback = IpAddr::V4(std::net::Ipv4Addr::LOCALHOST);
        let first = connect_from(&mut core, 1, loopback, now);
        let second = connect_from(&mut core, 2, loopback, now);
        open(&mut core, first, sid(1), &token(1), now);
        open(&mut core, second, sid(2), &token(2), now);
        assert!(!core.source_connections_full(loopback));
        assert!(!core.source_rooms_full(loopback));
    }

    const GRACE: Duration = Duration::from_mins(30);

    #[test]
    fn saved_rooms_resume_in_a_new_core_and_admit_viewers_again() {
        let now = Instant::now();
        let mut old = BrokerCore::new(CoreLimits {
            max_rooms: 3,
            max_rooms_per_source: 3,
            ..limits()
        });
        let connected = connect(&mut old, 1, now);
        open(&mut old, connected, sid(1), &token(1), now);
        let away = connect(&mut old, 2, now);
        open(&mut old, away, sid(2), &token(2), now);
        let DisconnectOutcome::HostSuspended(_) = old.disconnect(away, now) else {
            panic!("the host disconnect must suspend the room");
        };
        let bridge_host = connect(&mut old, 3, now);
        old.open_bridge_room(
            bridge_host,
            sid(3),
            JoinTokenDigest::from_token(&token(3)),
            HostResumeTokenDigest::from_token(&resume_token(3)),
            now,
        )
        .unwrap();

        let later = now + Duration::from_secs(10);
        let saved = old.saved_rooms(later);
        assert_eq!(
            saved.iter().map(|room| room.sid).collect::<Vec<_>>(),
            vec![sid(1), sid(2)],
            "bridge rooms are not saved"
        );
        assert_eq!(saved[0].host_offline_ms, None);
        assert_eq!(saved[1].host_offline_ms, Some(10_000));
        assert_eq!(saved[0].opened_by, SOURCE);

        let start = later + Duration::from_secs(2);
        let mut new = BrokerCore::new(limits());
        assert_eq!(
            new.restore_rooms(saved, Duration::from_secs(2), GRACE, start),
            2
        );
        assert!(new.source_rooms_full(SOURCE));

        let viewer = connect(&mut new, 1, start);
        assert_eq!(
            new.join_room(viewer, sid(1), &token(1), client(1), start),
            Err(ProtocolErrorCode::HostUnavailable),
            "viewers wait until the host is back"
        );
        let host = connect(&mut new, 2, start);
        assert_eq!(
            new.resume_room(host, sid(1), &resume_token(9), TerminalSeq::ZERO, start)
                .map(|_| ()),
            Err(ProtocolErrorCode::AuthenticationFailed)
        );
        let outcome = new
            .resume_room(host, sid(1), &resume_token(1), TerminalSeq::ZERO, start)
            .unwrap();
        assert!(outcome.displaced.is_none());
        new.join_room(viewer, sid(1), &token(1), client(1), start)
            .unwrap();
        let stranger = connect(&mut new, 3, start);
        assert_eq!(
            new.join_room(stranger, sid(1), &token(9), client(2), start)
                .map(|_| ()),
            Err(ProtocolErrorCode::InviteInvalid)
        );
    }

    #[test]
    fn restore_counts_the_downtime_against_the_host_reconnect_grace() {
        let now = Instant::now();
        let mut old = BrokerCore::new(limits());
        let host = connect(&mut old, 1, now);
        open(&mut old, host, sid(1), &token(1), now);
        let _ = old.disconnect(host, now);
        let mut saved = old.saved_rooms(now);
        saved[0].host_offline_ms = Some(29 * 60 * 1000);

        let start = now + Duration::from_hours(1);
        let mut new = BrokerCore::new(limits());
        assert_eq!(
            new.restore_rooms(saved.clone(), Duration::from_mins(1), GRACE, start),
            0,
            "29 minutes away plus 1 minute down used up the grace"
        );
        assert_eq!(
            new.restore_rooms(saved, Duration::from_secs(5), GRACE, start),
            1
        );
        assert_eq!(
            new.room(sid(1)).unwrap().host_disconnected_at(),
            start.checked_sub(Duration::from_secs(29 * 60 + 5))
        );
    }

    #[test]
    fn restore_skips_duplicates_and_rooms_beyond_the_cap() {
        let now = Instant::now();
        let mut old = BrokerCore::new(limits());
        for id in 1..=2 {
            let host = connect(&mut old, u64::from(id), now);
            open(&mut old, host, sid(id), &token(id), now);
        }
        let saved = old.saved_rooms(now);
        let mut new = BrokerCore::new(CoreLimits {
            max_rooms: 1,
            ..limits()
        });
        assert_eq!(
            new.restore_rooms(saved.clone(), Duration::ZERO, GRACE, now),
            1
        );
        assert_eq!(new.restore_rooms(saved, Duration::ZERO, GRACE, now), 0);
        assert_eq!(new.room_count(), 1);
    }

    #[test]
    fn expiry_closes_idle_rooms_and_only_timed_out_bootstrap_joiners() {
        let now = Instant::now();
        let mut core = BrokerCore::new(limits());
        let idle_host = connect(&mut core, 1, now);
        let idle_joiner = connect(&mut core, 2, now);
        let live_host = connect(&mut core, 3, now);
        let timed_out_joiner = connect(&mut core, 4, now);
        let active_joiner = connect(&mut core, 5, now);
        let bearer = token(1);

        open(&mut core, idle_host, sid(1), &bearer, now);
        core.join_room(idle_joiner, sid(1), &bearer, client(1), now)
            .unwrap();
        open(&mut core, live_host, sid(2), &bearer, now);
        core.join_room(timed_out_joiner, sid(2), &bearer, client(2), now)
            .unwrap();
        core.join_room(active_joiner, sid(2), &bearer, client(3), now)
            .unwrap();
        mark_joiner_active(&mut core, sid(2), client(3));
        core.touch_connection(live_host, now + Duration::from_secs(8));

        let expired = core.expire(
            now + Duration::from_secs(10),
            Duration::from_secs(10),
            Duration::from_secs(30),
            Duration::from_secs(5),
            Duration::from_secs(5),
        );
        assert_eq!(expired.room_teardowns.len(), 1);
        assert_eq!(expired.room_teardowns[0].sid, sid(1));
        assert_eq!(
            expired.room_teardowns[0].reason,
            RoomCloseReason::IdleTimeout
        );
        assert_eq!(expired.bootstrap_timeouts.len(), 1);
        assert_eq!(
            expired.bootstrap_timeouts[0].connection_id,
            timed_out_joiner
        );
        assert_eq!(expired.bootstrap_timeouts[0].left.sid, sid(2));
        assert_eq!(expired.bootstrap_timeouts[0].left.client_id, client(2));
        assert_eq!(
            expired.bootstrap_timeouts[0].left.presence,
            vec![ClientPresence {
                client_id: client(3),
                phase: JoinerPhase::Active,
            }]
        );
        assert!(core.room(sid(1)).is_none());
        assert!(core.room(sid(2)).is_some());
        assert!(core.connection_binding(idle_host).is_none());
        assert!(core.connection_binding(idle_joiner).is_none());
        assert!(core.connection_binding(timed_out_joiner).is_none());
        assert!(core.connection_binding(live_host).is_some());
        assert!(core.connection_binding(active_joiner).is_some());
    }

    #[test]
    fn sealed_sender_binding_and_per_route_replay_are_enforced() {
        let now = Instant::now();
        let mut core = BrokerCore::new(limits());
        let host = connect(&mut core, 1, now);
        let joiner = connect(&mut core, 2, now);
        let bearer = token(1);
        let room_id = sid(1);
        let client_id = client(1);
        let room_key = RoomKey::from_bytes([0x44; 32]);
        open(&mut core, host, room_id, &bearer, now);
        core.join_room(joiner, room_id, &bearer, client_id, now)
            .unwrap();

        let (session_envelope, session_frame) = sealed_frame(
            &room_key,
            room_id,
            SenderId::Host,
            1,
            RouteMetadataV1::SessionInfo,
            &SealedPayloadV1::SessionInfo {
                title: "shared shell".to_owned(),
                tool: "ssh".to_owned(),
                metadata: Box::new(muxdock_share_proto::payload::SessionMetadataV1::default()),
            },
        );
        let relayed = core
            .accept_sealed(
                host,
                &session_envelope,
                session_frame.clone(),
                now + Duration::from_secs(1),
            )
            .unwrap();
        assert_eq!(relayed.deliveries.len(), 1);
        match &relayed.deliveries[0] {
            RelayDelivery::Binary {
                connection_id,
                frame,
                direction,
                traffic: _,
                priority,
                overflow,
            } => {
                assert_eq!(*connection_id, joiner);
                assert_eq!(frame, &session_frame);
                assert_eq!(*direction, RelayDirection::HostToJoiner);
                assert_eq!(*priority, RelayPriority::Normal);
                assert_eq!(*overflow, RelayOverflowPolicy::DisconnectSlowConsumer);
            }
            RelayDelivery::Activate { .. } => panic!("expected binary relay"),
        }

        let duplicate = relay_failure(
            &core.accept_sealed(
                host,
                &session_envelope,
                session_frame,
                now + Duration::from_secs(2),
            ),
            "duplicate route sequence",
        );
        assert_eq!(
            duplicate,
            RelayFailure::fatal(ProtocolErrorCode::InvalidSequence)
        );

        let (resize_envelope, resize_frame) = sealed_frame(
            &room_key,
            room_id,
            SenderId::Host,
            1,
            RouteMetadataV1::TerminalResize {
                terminal_seq: TerminalSeq::new(1),
            },
            &SealedPayloadV1::TerminalResize {
                terminal_seq: TerminalSeq::new(1),
                cols: 120,
                rows: 40,
            },
        );
        let resize = core
            .accept_sealed(
                host,
                &resize_envelope,
                resize_frame,
                now + Duration::from_secs(3),
            )
            .unwrap();
        assert!(resize.deliveries.is_empty());
        assert_eq!(
            core.room(room_id).unwrap().last_terminal_seq(),
            TerminalSeq::new(1)
        );

        let (wrong_sender, wrong_sender_frame) = sealed_frame(
            &room_key,
            room_id,
            SenderId::Joiner(client_id),
            1,
            RouteMetadataV1::ViewerInput { plaintext_len: 1 },
            &SealedPayloadV1::ViewerInput { bytes: vec![b'x'] },
        );
        let failure = relay_failure(
            &core.accept_sealed(
                host,
                &wrong_sender,
                wrong_sender_frame,
                now + Duration::from_secs(4),
            ),
            "wrong sender binding",
        );
        assert_eq!(failure, RelayFailure::fatal(ProtocolErrorCode::InvalidRole));
    }

    #[test]
    fn snapshot_ack_flushes_later_terminal_events_before_activation() {
        let now = Instant::now();
        let mut core = BrokerCore::new(limits());
        let host = connect(&mut core, 1, now);
        let joiner = connect(&mut core, 2, now);
        let bearer = token(1);
        let room_id = sid(1);
        let client_id = client(1);
        let snapshot_id = SnapshotId::from_bytes([0x22; 16]);
        let room_key = RoomKey::from_bytes([0x55; 32]);
        open(&mut core, host, room_id, &bearer, now);
        core.join_room(joiner, room_id, &bearer, client_id, now)
            .unwrap();

        let (output_one_envelope, output_one_frame) = sealed_frame(
            &room_key,
            room_id,
            SenderId::Host,
            1,
            RouteMetadataV1::HostOutput {
                terminal_seq: TerminalSeq::new(1),
                plaintext_len: 3,
            },
            &SealedPayloadV1::HostOutput {
                terminal_seq: TerminalSeq::new(1),
                reset: true,
                decoded_len: 3,
                bytes: b"one".to_vec(),
            },
        );
        let output_one = core
            .accept_sealed(host, &output_one_envelope, output_one_frame, now)
            .unwrap();
        assert!(output_one.deliveries.is_empty());

        let (begin_envelope, begin_frame) = sealed_frame(
            &room_key,
            room_id,
            SenderId::Host,
            1,
            RouteMetadataV1::TerminalSnapshotBegin {
                snapshot_id,
                target_client_id: client_id,
                base_terminal_seq: TerminalSeq::new(1),
                format_version: SNAPSHOT_FORMAT_VERSION,
                compressed_size: 3,
            },
            &SealedPayloadV1::TerminalSnapshotBegin {
                snapshot_id,
                base_terminal_seq: TerminalSeq::new(1),
                format_version: SNAPSHOT_FORMAT_VERSION,
                compressed_size: 3,
                decoded_size: 3,
                sha256: [0x33; 32],
            },
        );
        let begin = core
            .accept_sealed(host, &begin_envelope, begin_frame, now)
            .unwrap();
        assert_eq!(begin.deliveries.len(), 1);

        let (resize_envelope, resize_frame) = sealed_frame(
            &room_key,
            room_id,
            SenderId::Host,
            1,
            RouteMetadataV1::TerminalResize {
                terminal_seq: TerminalSeq::new(2),
            },
            &SealedPayloadV1::TerminalResize {
                terminal_seq: TerminalSeq::new(2),
                cols: 100,
                rows: 30,
            },
        );
        let resize = core
            .accept_sealed(host, &resize_envelope, resize_frame.clone(), now)
            .unwrap();
        assert!(resize.deliveries.is_empty());

        let snapshot_bytes = vec![1, 2, 3];
        let (chunk_envelope, chunk_frame) = sealed_frame(
            &room_key,
            room_id,
            SenderId::Host,
            1,
            RouteMetadataV1::TerminalSnapshotChunk {
                snapshot_id,
                target_client_id: client_id,
                chunk_index: 0,
                plaintext_len: 3,
            },
            &SealedPayloadV1::TerminalSnapshotChunk {
                snapshot_id,
                chunk_index: 0,
                bytes: snapshot_bytes,
            },
        );
        let chunk = core
            .accept_sealed(host, &chunk_envelope, chunk_frame, now)
            .unwrap();
        assert_eq!(chunk.deliveries.len(), 1);

        let (finish_envelope, finish_frame) = sealed_frame(
            &room_key,
            room_id,
            SenderId::Host,
            1,
            RouteMetadataV1::TerminalSnapshotFinish {
                snapshot_id,
                target_client_id: client_id,
                total_chunks: 1,
            },
            &SealedPayloadV1::TerminalSnapshotFinish {
                snapshot_id,
                total_chunks: 1,
            },
        );
        let finish = core
            .accept_sealed(host, &finish_envelope, finish_frame, now)
            .unwrap();
        assert_eq!(finish.deliveries.len(), 1);

        let (ack_envelope, ack_frame) = sealed_frame(
            &room_key,
            room_id,
            SenderId::Joiner(client_id),
            1,
            RouteMetadataV1::TerminalSnapshotAck {
                snapshot_id,
                base_terminal_seq: TerminalSeq::new(1),
            },
            &SealedPayloadV1::TerminalSnapshotAck {
                snapshot_id,
                base_terminal_seq: TerminalSeq::new(1),
            },
        );
        let ack = core
            .accept_sealed(
                joiner,
                &ack_envelope,
                ack_frame.clone(),
                now + Duration::from_secs(1),
            )
            .unwrap();
        assert_eq!(ack.deliveries.len(), 3);
        match &ack.deliveries[..] {
            [
                RelayDelivery::Binary {
                    connection_id: ack_target,
                    frame: relayed_ack,
                    direction: RelayDirection::JoinerToHost,
                    traffic: _,
                    priority: RelayPriority::Normal,
                    overflow: RelayOverflowPolicy::CloseRoom { .. },
                },
                RelayDelivery::Binary {
                    connection_id: catch_up_target,
                    frame: catch_up,
                    direction: RelayDirection::HostToJoiner,
                    traffic: _,
                    priority: RelayPriority::Normal,
                    overflow: RelayOverflowPolicy::DisconnectSlowConsumer,
                },
                RelayDelivery::Activate {
                    connection_id: activation_target,
                    sid: activation_sid,
                    client_id: activation_client,
                },
            ] => {
                assert_eq!(*ack_target, host);
                assert_eq!(relayed_ack, &ack_frame);
                assert_eq!(*catch_up_target, joiner);
                assert_eq!(catch_up, &resize_frame);
                assert_eq!(*activation_target, joiner);
                assert_eq!(*activation_sid, room_id);
                assert_eq!(*activation_client, client_id);
            }
            _ => panic!("expected ack, catch-up, then activation"),
        }
        assert_eq!(
            core.room(room_id)
                .unwrap()
                .joiner(client_id)
                .unwrap()
                .phase(),
            JoinerPhase::Bootstrapping
        );

        let presence = core
            .activate_caught_up_joiner(joiner, room_id, client_id, now + Duration::from_secs(2))
            .unwrap();
        assert_eq!(presence.clients[0].phase, JoinerPhase::Active);
        assert_eq!(
            core.room(room_id)
                .unwrap()
                .joiner(client_id)
                .unwrap()
                .phase(),
            JoinerPhase::Active
        );

        let (output_three_envelope, output_three_frame) = sealed_frame(
            &room_key,
            room_id,
            SenderId::Host,
            2,
            RouteMetadataV1::HostOutput {
                terminal_seq: TerminalSeq::new(3),
                plaintext_len: 5,
            },
            &SealedPayloadV1::HostOutput {
                terminal_seq: TerminalSeq::new(3),
                reset: true,
                decoded_len: 5,
                bytes: b"three".to_vec(),
            },
        );
        let live = core
            .accept_sealed(
                host,
                &output_three_envelope,
                output_three_frame.clone(),
                now + Duration::from_secs(3),
            )
            .unwrap();
        match &live.deliveries[..] {
            [
                RelayDelivery::Binary {
                    connection_id,
                    frame,
                    direction: RelayDirection::HostToJoiner,
                    traffic: _,
                    priority: RelayPriority::Normal,
                    overflow: RelayOverflowPolicy::DisconnectSlowConsumer,
                },
            ] => {
                assert_eq!(*connection_id, joiner);
                assert_eq!(frame, &output_three_frame);
            }
            _ => panic!("expected one live output relay"),
        }
    }

    #[test]
    fn viewer_input_requires_active_permission_and_routes_to_host() {
        let now = Instant::now();
        let room_key = RoomKey::from_bytes([0x66; 32]);

        let mut bootstrapping = BrokerCore::new(limits());
        let host = connect(&mut bootstrapping, 1, now);
        let joiner = connect(&mut bootstrapping, 2, now);
        let bearer = token(1);
        open(&mut bootstrapping, host, sid(1), &bearer, now);
        bootstrapping
            .join_room(joiner, sid(1), &bearer, client(1), now)
            .unwrap();
        let (early_envelope, early_frame) = sealed_frame(
            &room_key,
            sid(1),
            SenderId::Joiner(client(1)),
            1,
            RouteMetadataV1::ViewerInput { plaintext_len: 1 },
            &SealedPayloadV1::ViewerInput { bytes: vec![b'a'] },
        );
        assert_eq!(
            relay_failure(
                &bootstrapping.accept_sealed(joiner, &early_envelope, early_frame, now),
                "bootstrapping viewer input",
            ),
            RelayFailure::fatal(ProtocolErrorCode::InvalidRole)
        );

        let mut disabled = BrokerCore::new(limits());
        let disabled_host = connect(&mut disabled, 3, now);
        let disabled_joiner = connect(&mut disabled, 4, now);
        open_with_input(&mut disabled, disabled_host, sid(2), &bearer, false, now);
        disabled
            .join_room(disabled_joiner, sid(2), &bearer, client(2), now)
            .unwrap();
        mark_joiner_active(&mut disabled, sid(2), client(2));
        let (disabled_envelope, disabled_frame) = sealed_frame(
            &room_key,
            sid(2),
            SenderId::Joiner(client(2)),
            1,
            RouteMetadataV1::ViewerInput { plaintext_len: 1 },
            &SealedPayloadV1::ViewerInput { bytes: vec![b'b'] },
        );
        assert_eq!(
            relay_failure(
                &disabled.accept_sealed(disabled_joiner, &disabled_envelope, disabled_frame, now,),
                "disabled viewer input",
            ),
            RelayFailure::recoverable(ProtocolErrorCode::InputDisabled)
        );

        let mut enabled = BrokerCore::new(limits());
        let enabled_host = connect(&mut enabled, 5, now);
        let enabled_joiner = connect(&mut enabled, 6, now);
        open(&mut enabled, enabled_host, sid(3), &bearer, now);
        enabled
            .join_room(enabled_joiner, sid(3), &bearer, client(3), now)
            .unwrap();
        mark_joiner_active(&mut enabled, sid(3), client(3));
        let (input_envelope, input_frame) = sealed_frame(
            &room_key,
            sid(3),
            SenderId::Joiner(client(3)),
            1,
            RouteMetadataV1::ViewerInput { plaintext_len: 1 },
            &SealedPayloadV1::ViewerInput { bytes: vec![b'c'] },
        );
        let input = enabled
            .accept_sealed(enabled_joiner, &input_envelope, input_frame.clone(), now)
            .unwrap();
        match &input.deliveries[..] {
            [
                RelayDelivery::Binary {
                    connection_id,
                    frame,
                    direction: RelayDirection::JoinerToHost,
                    traffic: _,
                    priority: RelayPriority::Normal,
                    overflow:
                        RelayOverflowPolicy::RejectSource {
                            source_connection_id,
                        },
                },
            ] => {
                assert_eq!(*connection_id, enabled_host);
                assert_eq!(frame, &input_frame);
                assert_eq!(*source_connection_id, enabled_joiner);
            }
            _ => panic!("expected viewer input relay to host"),
        }
    }

    #[test]
    fn execution_routes_host_requests_to_target_and_events_back_to_host() {
        let now = Instant::now();
        let room_key = RoomKey::from_bytes([0x77; 32]);
        let room_id = sid(7);
        let target_client = client(7);
        let bearer = token(7);
        let mut core = BrokerCore::new(limits());
        let host = connect(&mut core, 1, now);
        let joiner = connect(&mut core, 2, now);
        core.open_bridge_room(
            host,
            room_id,
            JoinTokenDigest::from_token(&bearer),
            HostResumeTokenDigest::from_token(&resume_token(room_id.as_bytes()[0])),
            now,
        )
        .unwrap();
        core.join_bridge_room(joiner, room_id, &bearer, target_client, now)
            .unwrap();

        let request = SealedPayloadV1::ExecutionRequest {
            request: Box::new(ExecuteRequestV1 {
                protocol_version: muxdock_share_proto::execution::AGENT_BRIDGE_PROTOCOL_VERSION,
                request_id: "request-7".into(),
                run_id: "run-7".into(),
                capability_id: "ssh-7".into(),
                cwd_relative: "repo".into(),
                argv: vec!["git".into(), "status".into()],
                timeout_ms: 30_000,
            }),
        };
        let (request_envelope, request_frame) = sealed_frame(
            &room_key,
            room_id,
            SenderId::Host,
            1,
            RouteMetadataV1::ExecutionRequest {
                target_client_id: target_client,
            },
            &request,
        );
        let routed = core
            .accept_sealed(host, &request_envelope, request_frame.clone(), now)
            .unwrap();
        assert!(matches!(
            routed.deliveries.as_slice(),
            [RelayDelivery::Binary {
                connection_id,
                direction: RelayDirection::HostToJoiner,
                frame,
                ..
            }] if *connection_id == joiner && frame == &request_frame
        ));

        let advertisement = SealedPayloadV1::ExecutionCapabilities {
            advertisement: Box::new(CapabilityAdvertisementV1 {
                protocol_version: muxdock_share_proto::execution::AGENT_BRIDGE_PROTOCOL_VERSION,
                generation: 1,
                capabilities: vec![ExecutionCapabilityV1 {
                    capability_id: "ssh-7".into(),
                    kind: ExecutionCapabilityKindV1::SshTarget,
                    label: "private build host".into(),
                    operations: vec![ExecutionOperationV1::Execute],
                    max_timeout_ms: 60_000,
                }],
            }),
        };
        let (advertisement_envelope, advertisement_frame) = sealed_frame(
            &room_key,
            room_id,
            SenderId::Joiner(target_client),
            1,
            RouteMetadataV1::ExecutionCapabilities,
            &advertisement,
        );
        let routed = core
            .accept_sealed(
                joiner,
                &advertisement_envelope,
                advertisement_frame.clone(),
                now,
            )
            .unwrap();
        assert!(matches!(
            routed.deliveries.as_slice(),
            [RelayDelivery::Binary {
                connection_id,
                direction: RelayDirection::JoinerToHost,
                frame,
                ..
            }] if *connection_id == host && frame == &advertisement_frame
        ));

        let event = SealedPayloadV1::ExecutionEvent {
            event: Box::new(ExecutionEventV1::Started {
                request_id: "request-7".into(),
                run_id: "run-7".into(),
            }),
        };
        let (event_envelope, event_frame) = sealed_frame(
            &room_key,
            room_id,
            SenderId::Joiner(target_client),
            2,
            RouteMetadataV1::ExecutionEvent,
            &event,
        );
        let routed = core
            .accept_sealed(joiner, &event_envelope, event_frame.clone(), now)
            .unwrap();
        assert!(matches!(
            routed.deliveries.as_slice(),
            [RelayDelivery::Binary {
                connection_id,
                direction: RelayDirection::JoinerToHost,
                frame,
                ..
            }] if *connection_id == host && frame == &event_frame
        ));
    }

    #[test]
    fn bridge_room_is_active_without_bootstrap_and_has_one_executor() {
        let now = Instant::now();
        let room_id = sid(8);
        let bearer = token(8);
        let room_key = RoomKey::from_bytes([0x78; 32]);
        let mut core = BrokerCore::new(limits());
        let host = connect(&mut core, 8, now);
        let executor = connect(&mut core, 9, now);
        let second = connect(&mut core, 10, now);
        core.open_bridge_room(
            host,
            room_id,
            JoinTokenDigest::from_token(&bearer),
            HostResumeTokenDigest::from_token(&resume_token(8)),
            now,
        )
        .unwrap();
        core.join_bridge_room(executor, room_id, &bearer, client(8), now)
            .unwrap();
        assert_eq!(
            core.room(room_id)
                .unwrap()
                .joiner(client(8))
                .unwrap()
                .phase(),
            JoinerPhase::Active
        );
        assert_eq!(
            core.join_bridge_room(second, room_id, &bearer, client(9), now),
            Err(ProtocolErrorCode::RateLimited)
        );

        let viewer_input = SealedPayloadV1::ViewerInput { bytes: vec![b'x'] };
        let (envelope, frame) = sealed_frame(
            &room_key,
            room_id,
            SenderId::Joiner(client(8)),
            1,
            RouteMetadataV1::ViewerInput { plaintext_len: 1 },
            &viewer_input,
        );
        let error = core.accept_sealed(executor, &envelope, frame, now).err();
        assert_eq!(
            error.map(|failure| failure.code),
            Some(ProtocolErrorCode::InvalidRole)
        );

        assert!(matches!(
            core.disconnect(host, now),
            DisconnectOutcome::RoomClosed(teardown) if teardown.sid == room_id
        ));
        assert_eq!(core.room_count(), 0);
        assert_eq!(core.connection_count(), 1);
        assert!(matches!(
            core.disconnect(second, now),
            DisconnectOutcome::None
        ));
        assert_eq!(core.connection_count(), 0);
    }

    #[test]
    fn normal_room_rejects_agent_bridge_execution_routes() {
        let now = Instant::now();
        let room_id = sid(9);
        let bearer = token(9);
        let target_client = client(9);
        let room_key = RoomKey::from_bytes([0x79; 32]);
        let mut core = BrokerCore::new(limits());
        let host = connect(&mut core, 11, now);
        let joiner = connect(&mut core, 12, now);
        open(&mut core, host, room_id, &bearer, now);
        core.join_room(joiner, room_id, &bearer, target_client, now)
            .unwrap();
        mark_joiner_active(&mut core, room_id, target_client);
        let request = SealedPayloadV1::ExecutionRequest {
            request: Box::new(ExecuteRequestV1 {
                protocol_version: muxdock_share_proto::execution::AGENT_BRIDGE_PROTOCOL_VERSION,
                request_id: "normal-room-request".into(),
                run_id: "normal-room-run".into(),
                capability_id: "workspace-9".into(),
                cwd_relative: "src".into(),
                argv: vec!["git".into(), "status".into()],
                timeout_ms: 30_000,
            }),
        };
        let (envelope, frame) = sealed_frame(
            &room_key,
            room_id,
            SenderId::Host,
            1,
            RouteMetadataV1::ExecutionRequest {
                target_client_id: target_client,
            },
            &request,
        );
        let error = core.accept_sealed(host, &envelope, frame, now).err();
        assert_eq!(
            error.map(|failure| failure.code),
            Some(ProtocolErrorCode::InvalidRole)
        );
    }

    fn transcript_request_payload() -> SealedPayloadV1 {
        SealedPayloadV1::TranscriptRequest {
            request: TranscriptRequestV1 {
                request_id: RequestId::from_bytes([0x21; 16]),
                binding: Some("abc".into()),
                offset: 0,
                max_bytes: 1024,
            },
        }
    }

    fn transcript_response_payload() -> SealedPayloadV1 {
        SealedPayloadV1::TranscriptResponse {
            response: TranscriptResponseV1 {
                request_id: RequestId::from_bytes([0x21; 16]),
                binding: Some("abc".into()),
                status: Some(AgentStatusV1::Idle),
                input_idle_ms: Some(5_000),
                read: TranscriptReadV1::Bytes {
                    file_len: 2,
                    bytes: b"{}".to_vec(),
                },
            },
        }
    }

    #[test]
    fn transcript_requests_reach_the_host_and_answers_only_the_joiner_that_asked() {
        let now = Instant::now();
        let room_id = sid(10);
        let bearer = token(10);
        let room_key = RoomKey::from_bytes([0x7a; 32]);
        let mut core = BrokerCore::new(limits());
        let host = connect(&mut core, 20, now);
        let asking = connect(&mut core, 21, now);
        let other = connect(&mut core, 22, now);
        open(&mut core, host, room_id, &bearer, now);
        core.join_room(asking, room_id, &bearer, client(21), now)
            .unwrap();
        core.join_room(other, room_id, &bearer, client(22), now)
            .unwrap();
        mark_joiner_active(&mut core, room_id, client(21));
        mark_joiner_active(&mut core, room_id, client(22));

        let (envelope, frame) = sealed_frame(
            &room_key,
            room_id,
            SenderId::Joiner(client(21)),
            1,
            RouteMetadataV1::TranscriptRequest,
            &transcript_request_payload(),
        );
        let routed = core
            .accept_sealed(asking, &envelope, frame.clone(), now)
            .unwrap();
        match routed.deliveries.as_slice() {
            [
                RelayDelivery::Binary {
                    connection_id,
                    frame: delivered,
                    direction: RelayDirection::JoinerToHost,
                    overflow:
                        RelayOverflowPolicy::RejectSource {
                            source_connection_id,
                        },
                    ..
                },
            ] => {
                assert_eq!(*connection_id, host);
                assert_eq!(delivered, &frame);
                assert_eq!(*source_connection_id, asking);
            }
            _ => panic!("expected the transcript request to reach the host only"),
        }

        let (envelope, frame) = sealed_frame(
            &room_key,
            room_id,
            SenderId::Host,
            1,
            RouteMetadataV1::TranscriptResponse {
                target_client_id: client(21),
            },
            &transcript_response_payload(),
        );
        let routed = core
            .accept_sealed(host, &envelope, frame.clone(), now)
            .unwrap();
        assert!(matches!(
            routed.deliveries.as_slice(),
            [RelayDelivery::Binary {
                connection_id,
                direction: RelayDirection::HostToJoiner,
                priority: RelayPriority::Bulk,
                frame: delivered,
                ..
            }] if *connection_id == asking && delivered == &frame
        ));

        // A joiner that left while the host read: the answer is dropped and
        // the host stays connected.
        let (envelope, frame) = sealed_frame(
            &room_key,
            room_id,
            SenderId::Host,
            2,
            RouteMetadataV1::TranscriptResponse {
                target_client_id: client(23),
            },
            &transcript_response_payload(),
        );
        let routed = core.accept_sealed(host, &envelope, frame, now).unwrap();
        assert!(routed.deliveries.is_empty());
        assert!(routed.responses.is_empty());
    }

    #[test]
    fn transcript_requests_need_an_active_joiner_and_input() {
        let now = Instant::now();
        let room_id = sid(11);
        let bearer = token(11);
        let room_key = RoomKey::from_bytes([0x7b; 32]);
        let mut core = BrokerCore::new(limits());
        let host = connect(&mut core, 30, now);
        let joiner = connect(&mut core, 31, now);
        open(&mut core, host, room_id, &bearer, now);
        core.join_room(joiner, room_id, &bearer, client(31), now)
            .unwrap();
        let (envelope, frame) = sealed_frame(
            &room_key,
            room_id,
            SenderId::Joiner(client(31)),
            1,
            RouteMetadataV1::TranscriptRequest,
            &transcript_request_payload(),
        );
        let bootstrapping = core.accept_sealed(joiner, &envelope, frame, now).err();
        assert!(matches!(
            bootstrapping,
            Some(RelayFailure {
                code: ProtocolErrorCode::InvalidRole,
                close_connection: true,
            })
        ));

        let room_id = sid(12);
        let bearer = token(12);
        let host = connect(&mut core, 32, now);
        let joiner = connect(&mut core, 33, now);
        open_with_input(&mut core, host, room_id, &bearer, false, now);
        core.join_room(joiner, room_id, &bearer, client(33), now)
            .unwrap();
        mark_joiner_active(&mut core, room_id, client(33));
        let (envelope, frame) = sealed_frame(
            &room_key,
            room_id,
            SenderId::Joiner(client(33)),
            1,
            RouteMetadataV1::TranscriptRequest,
            &transcript_request_payload(),
        );
        let disabled = core.accept_sealed(joiner, &envelope, frame, now).err();
        assert!(matches!(
            disabled,
            Some(RelayFailure {
                code: ProtocolErrorCode::InputDisabled,
                close_connection: false,
            })
        ));
    }

    #[test]
    fn bridge_rooms_refuse_transcript_routes() {
        let now = Instant::now();
        let room_id = sid(13);
        let bearer = token(13);
        let room_key = RoomKey::from_bytes([0x7c; 32]);
        let mut core = BrokerCore::new(limits());
        let host = connect(&mut core, 40, now);
        let executor = connect(&mut core, 41, now);
        core.open_bridge_room(
            host,
            room_id,
            JoinTokenDigest::from_token(&bearer),
            HostResumeTokenDigest::from_token(&resume_token(13)),
            now,
        )
        .unwrap();
        core.join_bridge_room(executor, room_id, &bearer, client(41), now)
            .unwrap();

        let (envelope, frame) = sealed_frame(
            &room_key,
            room_id,
            SenderId::Joiner(client(41)),
            1,
            RouteMetadataV1::TranscriptRequest,
            &transcript_request_payload(),
        );
        let request = core.accept_sealed(executor, &envelope, frame, now).err();
        assert_eq!(
            request.map(|failure| failure.code),
            Some(ProtocolErrorCode::InvalidRole)
        );

        let (envelope, frame) = sealed_frame(
            &room_key,
            room_id,
            SenderId::Host,
            1,
            RouteMetadataV1::TranscriptResponse {
                target_client_id: client(41),
            },
            &transcript_response_payload(),
        );
        let response = core.accept_sealed(host, &envelope, frame, now).err();
        assert_eq!(
            response.map(|failure| failure.code),
            Some(ProtocolErrorCode::InvalidRole)
        );
    }

    #[test]
    fn bootstrap_overflow_disconnects_only_the_affected_joiner() {
        let now = Instant::now();
        let mut core = BrokerCore::new(CoreLimits {
            bootstrap_max_frames: 1,
            ..limits()
        });
        let host = connect(&mut core, 1, now);
        let first_joiner = connect(&mut core, 2, now);
        let second_joiner = connect(&mut core, 3, now);
        let bearer = token(1);
        let room_id = sid(1);
        let room_key = RoomKey::from_bytes([0x77; 32]);
        open(&mut core, host, room_id, &bearer, now);
        core.join_room(first_joiner, room_id, &bearer, client(1), now)
            .unwrap();

        let (first_envelope, first_frame) = sealed_frame(
            &room_key,
            room_id,
            SenderId::Host,
            1,
            RouteMetadataV1::HostOutput {
                terminal_seq: TerminalSeq::new(1),
                plaintext_len: 1,
            },
            &SealedPayloadV1::HostOutput {
                terminal_seq: TerminalSeq::new(1),
                reset: true,
                decoded_len: 1,
                bytes: vec![b'a'],
            },
        );
        core.accept_sealed(host, &first_envelope, first_frame, now)
            .unwrap();

        core.join_room(second_joiner, room_id, &bearer, client(2), now)
            .unwrap();
        let (second_envelope, second_frame) = sealed_frame(
            &room_key,
            room_id,
            SenderId::Host,
            2,
            RouteMetadataV1::HostOutput {
                terminal_seq: TerminalSeq::new(2),
                plaintext_len: 1,
            },
            &SealedPayloadV1::HostOutput {
                terminal_seq: TerminalSeq::new(2),
                reset: true,
                decoded_len: 1,
                bytes: vec![b'b'],
            },
        );
        let outcome = core
            .accept_sealed(host, &second_envelope, second_frame, now)
            .unwrap();
        assert_eq!(
            outcome.disconnects,
            vec![RelayDisconnect {
                connection_id: first_joiner,
                code: ProtocolErrorCode::BootstrapOverflow,
            }]
        );
        assert!(outcome.deliveries.is_empty());

        let room = core.room(room_id).unwrap();
        assert!(matches!(
            room.joiners.get(&client(1)).unwrap().relay,
            JoinerRelayState::Failed
        ));
        assert!(matches!(
            room.joiners.get(&client(2)).unwrap().relay,
            JoinerRelayState::Bootstrapping(_)
        ));
        assert_eq!(room.last_terminal_seq(), TerminalSeq::new(2));
        assert_eq!(
            core.connection_binding(host),
            Some(ConnectionBinding::Host { sid: room_id })
        );
    }

    #[test]
    fn bootstrap_frame_holds_global_memory_until_joiner_cleanup() {
        let now = Instant::now();
        let mut core = BrokerCore::new(limits());
        let host = connect(&mut core, 1, now);
        let joiner = connect(&mut core, 2, now);
        let bearer = token(1);
        let room_id = sid(1);
        let room_key = RoomKey::from_bytes([0x91; 32]);
        let budget = Arc::new(RelayMemoryBudget::new(1024 * 1024));
        open(&mut core, host, room_id, &bearer, now);
        core.join_room(joiner, room_id, &bearer, client(1), now)
            .unwrap();
        let (envelope, frame) = sealed_frame_with_budget(
            &room_key,
            room_id,
            SenderId::Host,
            1,
            RouteMetadataV1::HostOutput {
                terminal_seq: TerminalSeq::new(1),
                plaintext_len: 1,
            },
            &SealedPayloadV1::HostOutput {
                terminal_seq: TerminalSeq::new(1),
                reset: true,
                decoded_len: 1,
                bytes: vec![b'x'],
            },
            &budget,
        );
        let frame_len = frame.len();

        let relayed = core.accept_sealed(host, &envelope, frame, now).unwrap();
        assert!(relayed.deliveries.is_empty());
        assert_eq!(budget.used_bytes(), frame_len);

        assert!(matches!(
            core.disconnect(joiner, now),
            DisconnectOutcome::JoinerLeft(_)
        ));
        assert_eq!(budget.used_bytes(), 0);
    }

    #[test]
    fn snapshot_chunk_mismatch_fails_only_the_target_joiner() {
        let now = Instant::now();
        let mut core = BrokerCore::new(limits());
        let host = connect(&mut core, 1, now);
        let joiner = connect(&mut core, 2, now);
        let bearer = token(1);
        let room_id = sid(1);
        let client_id = client(1);
        let snapshot_id = SnapshotId::from_bytes([0x33; 16]);
        let room_key = RoomKey::from_bytes([0x88; 32]);
        open(&mut core, host, room_id, &bearer, now);
        core.join_room(joiner, room_id, &bearer, client_id, now)
            .unwrap();

        let (begin_envelope, begin_frame) = sealed_frame(
            &room_key,
            room_id,
            SenderId::Host,
            1,
            RouteMetadataV1::TerminalSnapshotBegin {
                snapshot_id,
                target_client_id: client_id,
                base_terminal_seq: TerminalSeq::ZERO,
                format_version: SNAPSHOT_FORMAT_VERSION,
                compressed_size: 3,
            },
            &SealedPayloadV1::TerminalSnapshotBegin {
                snapshot_id,
                base_terminal_seq: TerminalSeq::ZERO,
                format_version: SNAPSHOT_FORMAT_VERSION,
                compressed_size: 3,
                decoded_size: 3,
                sha256: [0x99; 32],
            },
        );
        core.accept_sealed(host, &begin_envelope, begin_frame, now)
            .unwrap();

        let (chunk_envelope, chunk_frame) = sealed_frame(
            &room_key,
            room_id,
            SenderId::Host,
            1,
            RouteMetadataV1::TerminalSnapshotChunk {
                snapshot_id,
                target_client_id: client_id,
                chunk_index: 1,
                plaintext_len: 3,
            },
            &SealedPayloadV1::TerminalSnapshotChunk {
                snapshot_id,
                chunk_index: 1,
                bytes: vec![1, 2, 3],
            },
        );
        let failure = core
            .accept_sealed(host, &chunk_envelope, chunk_frame, now)
            .unwrap();
        assert_eq!(
            failure.disconnects,
            vec![RelayDisconnect {
                connection_id: joiner,
                code: ProtocolErrorCode::SnapshotInvalid,
            }]
        );
        assert_eq!(
            failure.responses,
            vec![(host, ProtocolErrorCode::SnapshotInvalid)]
        );
        assert!(core.room(room_id).is_some());
        assert!(core.connection_binding(host).is_some());
    }

    #[test]
    fn file_fetch_reuses_attachment_credit_in_the_reverse_direction() {
        let now = Instant::now();
        let mut core = BrokerCore::new(limits());
        let host = connect(&mut core, 1, now);
        let joiner = connect(&mut core, 2, now);
        let room_id = sid(1);
        let client_id = client(1);
        let bearer = token(1);
        let room_key = RoomKey::from_bytes([0x81; 32]);
        let transfer_id = TransferId::from_bytes([0x82; 16]);
        open(&mut core, host, room_id, &bearer, now);
        core.join_room(joiner, room_id, &bearer, client_id, now)
            .unwrap();
        mark_joiner_active(&mut core, room_id, client_id);

        let (request_envelope, request_frame) = sealed_frame(
            &room_key,
            room_id,
            SenderId::Joiner(client_id),
            1,
            RouteMetadataV1::FileFetchRequest { transfer_id },
            &SealedPayloadV1::FileFetchRequest {
                transfer_id,
                kind: FileFetchKindV1::AbsPosix,
                text: "/tmp/report.txt".into(),
            },
        );
        let requested = core
            .accept_sealed(joiner, &request_envelope, request_frame, now)
            .unwrap();
        assert!(matches!(
            requested.deliveries.as_slice(),
            [RelayDelivery::Binary {
                connection_id,
                direction: RelayDirection::JoinerToHost,
                ..
            }] if *connection_id == host
        ));
        assert_eq!(core.attachment_inflight_count(), 1);

        let (response_envelope, response_frame) = sealed_frame(
            &room_key,
            room_id,
            SenderId::Host,
            1,
            RouteMetadataV1::FileFetchResponse {
                transfer_id,
                client_id,
                declared_size: Some(1),
            },
            &SealedPayloadV1::FileFetchResponse {
                transfer_id,
                response: FileFetchResponseV1::Offered {
                    declared_size: 1,
                    display_name: "report.txt".into(),
                    mime: Some("text/plain".into()),
                },
            },
        );
        let offered = core
            .accept_sealed(host, &response_envelope, response_frame, now)
            .unwrap();
        assert_eq!(offered.attachment_started.len(), 1);
        assert!(matches!(
            offered.deliveries.as_slice(),
            [RelayDelivery::Binary {
                connection_id,
                direction: RelayDirection::HostToJoiner,
                ..
            }] if *connection_id == joiner
        ));

        let (ack_envelope, ack_frame) = sealed_frame(
            &room_key,
            room_id,
            SenderId::Joiner(client_id),
            1,
            RouteMetadataV1::AttachmentAck {
                transfer_id,
                client_id,
                next_chunk_index: 0,
                credit_chunks: 1,
            },
            &SealedPayloadV1::AttachmentAck {
                transfer_id,
                next_chunk_index: 0,
                credit_chunks: 1,
            },
        );
        let acked = core
            .accept_sealed(joiner, &ack_envelope, ack_frame, now)
            .unwrap();
        assert!(matches!(
            acked.deliveries.as_slice(),
            [RelayDelivery::Binary {
                connection_id,
                direction: RelayDirection::JoinerToHost,
                ..
            }] if *connection_id == host
        ));

        let (chunk_envelope, chunk_frame) = sealed_frame(
            &room_key,
            room_id,
            SenderId::Host,
            1,
            RouteMetadataV1::AttachmentChunk {
                transfer_id,
                client_id,
                chunk_index: 0,
                plaintext_len: 1,
            },
            &SealedPayloadV1::AttachmentChunk {
                transfer_id,
                chunk_index: 0,
                bytes: vec![0x83],
            },
        );
        let chunked = core
            .accept_sealed(host, &chunk_envelope, chunk_frame, now)
            .unwrap();
        assert!(matches!(
            chunked.deliveries.as_slice(),
            [RelayDelivery::Binary {
                connection_id,
                direction: RelayDirection::HostToJoiner,
                priority: RelayPriority::Bulk,
                ..
            }] if *connection_id == joiner
        ));

        let (final_ack_envelope, final_ack_frame) = sealed_frame(
            &room_key,
            room_id,
            SenderId::Joiner(client_id),
            2,
            RouteMetadataV1::AttachmentAck {
                transfer_id,
                client_id,
                next_chunk_index: 1,
                credit_chunks: 0,
            },
            &SealedPayloadV1::AttachmentAck {
                transfer_id,
                next_chunk_index: 1,
                credit_chunks: 0,
            },
        );
        core.accept_sealed(joiner, &final_ack_envelope, final_ack_frame, now)
            .unwrap();

        let (finish_envelope, finish_frame) = sealed_frame(
            &room_key,
            room_id,
            SenderId::Host,
            1,
            RouteMetadataV1::AttachmentFinish {
                transfer_id,
                client_id,
            },
            &SealedPayloadV1::AttachmentFinish {
                transfer_id,
                total_size: 1,
                total_chunks: 1,
                sha256: [0x84; 32],
            },
        );
        core.accept_sealed(host, &finish_envelope, finish_frame, now)
            .unwrap();

        let (result_envelope, result_frame) = sealed_frame(
            &room_key,
            room_id,
            SenderId::Joiner(client_id),
            1,
            RouteMetadataV1::AttachmentResult {
                transfer_id,
                client_id,
            },
            &SealedPayloadV1::AttachmentResult {
                transfer_id,
                result: AttachmentResultV1::Accepted {
                    reference: "downloaded".into(),
                },
            },
        );
        let completed = core
            .accept_sealed(joiner, &result_envelope, result_frame, now)
            .unwrap();
        assert_eq!(completed.attachment_completed.len(), 1);
        assert!(matches!(
            completed.deliveries.as_slice(),
            [RelayDelivery::Binary {
                connection_id,
                direction: RelayDirection::JoinerToHost,
                ..
            }] if *connection_id == host
        ));
        assert_eq!(core.attachment_inflight_count(), 0);
    }

    #[test]
    fn reverse_transfer_protocol_errors_are_reported_to_the_joiner_sender() {
        let now = Instant::now();
        let mut core = BrokerCore::new(limits());
        let host = connect(&mut core, 1, now);
        let joiner = connect(&mut core, 2, now);
        let room_id = sid(1);
        let client_id = client(1);
        let bearer = token(1);
        open(&mut core, host, room_id, &bearer, now);
        core.join_room(joiner, room_id, &bearer, client_id, now)
            .unwrap();
        mark_joiner_active(&mut core, room_id, client_id);

        let transfer_id = install_test_transfer(
            &mut core,
            room_id,
            client_id,
            AttachmentTransferDirection::HostToJoiner,
            AttachmentTransferPhase::Offered,
            now,
        );
        let invalid_ack = core.rooms.get_mut(&room_id).unwrap().relay_attachment_ack(
            AttachmentAckRoute {
                client_id,
                direction: AttachmentTransferDirection::HostToJoiner,
                transfer_id,
                next_chunk_index: 1,
                credit_chunks: 1,
            },
            test_relay_frame(),
            now,
        );
        assert_eq!(
            invalid_ack.responses,
            vec![(joiner, ProtocolErrorCode::AttachmentProtocolError)]
        );
        assert_eq!(invalid_ack.attachment_aborts.len(), 1);

        let transfer_id = install_test_transfer(
            &mut core,
            room_id,
            client_id,
            AttachmentTransferDirection::HostToJoiner,
            AttachmentTransferPhase::Offered,
            now,
        );
        let premature_result = core
            .rooms
            .get_mut(&room_id)
            .unwrap()
            .relay_attachment_result(
                client_id,
                AttachmentTransferDirection::HostToJoiner,
                transfer_id,
                test_relay_frame(),
                now,
            );
        assert_eq!(
            premature_result.responses,
            vec![(joiner, ProtocolErrorCode::AttachmentProtocolError)]
        );
        assert_eq!(premature_result.attachment_aborts.len(), 1);
    }

    #[test]
    fn joiner_disconnect_uses_the_reverse_transfer_receiver_reason() {
        let now = Instant::now();
        let mut core = BrokerCore::new(limits());
        let host = connect(&mut core, 1, now);
        let joiner = connect(&mut core, 2, now);
        let room_id = sid(1);
        let client_id = client(1);
        let bearer = token(1);
        open(&mut core, host, room_id, &bearer, now);
        core.join_room(joiner, room_id, &bearer, client_id, now)
            .unwrap();
        mark_joiner_active(&mut core, room_id, client_id);
        install_test_transfer(
            &mut core,
            room_id,
            client_id,
            AttachmentTransferDirection::HostToJoiner,
            AttachmentTransferPhase::Offered,
            now,
        );

        let DisconnectOutcome::JoinerLeft(left) =
            core.disconnect(joiner, now + Duration::from_secs(1))
        else {
            panic!("expected the joiner to leave");
        };
        assert_eq!(
            left.attachment_abort.unwrap().reason,
            AttachmentAbortReason::ReceiverUnavailable
        );
    }

    #[test]
    fn rejected_file_fetch_clears_the_shared_attachment_slot() {
        let now = Instant::now();
        let mut core = BrokerCore::new(limits());
        let host = connect(&mut core, 1, now);
        let joiner = connect(&mut core, 2, now);
        let room_id = sid(1);
        let client_id = client(1);
        let bearer = token(1);
        let room_key = RoomKey::from_bytes([0x85; 32]);
        let transfer_id = TransferId::from_bytes([0x86; 16]);
        open(&mut core, host, room_id, &bearer, now);
        core.join_room(joiner, room_id, &bearer, client_id, now)
            .unwrap();
        mark_joiner_active(&mut core, room_id, client_id);

        let (request_envelope, request_frame) = sealed_frame(
            &room_key,
            room_id,
            SenderId::Joiner(client_id),
            1,
            RouteMetadataV1::FileFetchRequest { transfer_id },
            &SealedPayloadV1::FileFetchRequest {
                transfer_id,
                kind: FileFetchKindV1::Filename,
                text: "missing.pdf".into(),
            },
        );
        core.accept_sealed(joiner, &request_envelope, request_frame, now)
            .unwrap();
        assert_eq!(core.attachment_inflight_count(), 1);

        let upload_transfer = TransferId::from_bytes([0x8C; 16]);
        let (offer_envelope, offer_frame) = sealed_frame(
            &room_key,
            room_id,
            SenderId::Joiner(client_id),
            1,
            RouteMetadataV1::AttachmentOffer {
                transfer_id: upload_transfer,
                declared_size: 1,
            },
            &SealedPayloadV1::AttachmentOffer {
                transfer_id: upload_transfer,
                kind: AttachmentKindV1::File,
                declared_size: 1,
                display_name: "upload.txt".into(),
                mime: Some("text/plain".into()),
            },
        );
        let blocked_upload = core
            .accept_sealed(joiner, &offer_envelope, offer_frame, now)
            .unwrap();
        assert_eq!(
            blocked_upload.responses,
            vec![(joiner, ProtocolErrorCode::AttachmentInFlight)]
        );
        assert_eq!(core.attachment_inflight_count(), 1);

        let (response_envelope, response_frame) = sealed_frame(
            &room_key,
            room_id,
            SenderId::Host,
            1,
            RouteMetadataV1::FileFetchResponse {
                transfer_id,
                client_id,
                declared_size: None,
            },
            &SealedPayloadV1::FileFetchResponse {
                transfer_id,
                response: FileFetchResponseV1::Rejected {
                    reason: AttachmentAbortReason::NotFound,
                },
            },
        );
        let rejected = core
            .accept_sealed(host, &response_envelope, response_frame, now)
            .unwrap();
        assert!(rejected.attachment_aborts.is_empty());
        assert_eq!(core.attachment_inflight_count(), 0);
        assert!(core.connection_binding(host).is_some());
        assert!(core.connection_binding(joiner).is_some());
    }

    #[test]
    fn host_fetch_frame_memory_pressure_aborts_only_a_matching_download() {
        let now = Instant::now();
        let mut core = BrokerCore::new(limits());
        let host = connect(&mut core, 1, now);
        let joiner = connect(&mut core, 2, now);
        let room_id = sid(1);
        let client_id = client(1);
        let bearer = token(1);
        let room_key = RoomKey::from_bytes([0x87; 32]);
        let transfer_id = TransferId::from_bytes([0x88; 16]);
        open(&mut core, host, room_id, &bearer, now);
        core.join_room(joiner, room_id, &bearer, client_id, now)
            .unwrap();
        mark_joiner_active(&mut core, room_id, client_id);

        let (request_envelope, request_frame) = sealed_frame(
            &room_key,
            room_id,
            SenderId::Joiner(client_id),
            1,
            RouteMetadataV1::FileFetchRequest { transfer_id },
            &SealedPayloadV1::FileFetchRequest {
                transfer_id,
                kind: FileFetchKindV1::Filename,
                text: "report.pdf".into(),
            },
        );
        core.accept_sealed(joiner, &request_envelope, request_frame, now)
            .unwrap();

        let other_transfer = TransferId::from_bytes([0x89; 16]);
        let (unrelated, _unrelated_frame) = sealed_frame(
            &room_key,
            room_id,
            SenderId::Host,
            1,
            RouteMetadataV1::AttachmentAck {
                transfer_id: other_transfer,
                client_id,
                next_chunk_index: 0,
                credit_chunks: 1,
            },
            &SealedPayloadV1::AttachmentAck {
                transfer_id: other_transfer,
                next_chunk_index: 0,
                credit_chunks: 1,
            },
        );
        assert!(
            core.abort_host_to_joiner_attachment_for_pressure(host, &unrelated, now)
                .is_none()
        );
        assert_eq!(core.attachment_inflight_count(), 1);

        let (response, response_frame) = sealed_frame(
            &room_key,
            room_id,
            SenderId::Host,
            1,
            RouteMetadataV1::FileFetchResponse {
                transfer_id,
                client_id,
                declared_size: Some(1),
            },
            &SealedPayloadV1::FileFetchResponse {
                transfer_id,
                response: FileFetchResponseV1::Offered {
                    declared_size: 1,
                    display_name: "report.pdf".into(),
                    mime: Some("application/pdf".into()),
                },
            },
        );
        core.accept_sealed(host, &response, response_frame, now)
            .unwrap();
        let (ack, ack_frame) = sealed_frame(
            &room_key,
            room_id,
            SenderId::Joiner(client_id),
            1,
            RouteMetadataV1::AttachmentAck {
                transfer_id,
                client_id,
                next_chunk_index: 0,
                credit_chunks: 1,
            },
            &SealedPayloadV1::AttachmentAck {
                transfer_id,
                next_chunk_index: 0,
                credit_chunks: 1,
            },
        );
        core.accept_sealed(joiner, &ack, ack_frame, now).unwrap();
        let (chunk, _chunk_frame) = sealed_frame(
            &room_key,
            room_id,
            SenderId::Host,
            1,
            RouteMetadataV1::AttachmentChunk {
                transfer_id,
                client_id,
                chunk_index: 0,
                plaintext_len: 1,
            },
            &SealedPayloadV1::AttachmentChunk {
                transfer_id,
                chunk_index: 0,
                bytes: vec![1],
            },
        );
        let aborted = core
            .abort_host_to_joiner_attachment_for_pressure(host, &chunk, now)
            .unwrap();
        assert_eq!(aborted.reason, AttachmentAbortReason::ReceiverUnavailable);
        assert_eq!(
            aborted.response,
            Some((host, ProtocolErrorCode::SlowConsumer))
        );
        assert_eq!(core.attachment_inflight_count(), 0);
        assert!(core.room(room_id).is_some());
        assert!(core.connection_binding(host).is_some());
        assert!(core.connection_binding(joiner).is_some());
    }

    #[test]
    fn broker_rechecks_joiner_attachment_client_binding() {
        let now = Instant::now();
        let mut core = BrokerCore::new(limits());
        let host = connect(&mut core, 1, now);
        let joiner = connect(&mut core, 2, now);
        let room_id = sid(1);
        let client_id = client(1);
        let bearer = token(1);
        let room_key = RoomKey::from_bytes([0x8A; 32]);
        let transfer_id = TransferId::from_bytes([0x8B; 16]);
        open(&mut core, host, room_id, &bearer, now);
        core.join_room(joiner, room_id, &bearer, client_id, now)
            .unwrap();
        mark_joiner_active(&mut core, room_id, client_id);
        let (_envelope, frame) = sealed_frame(
            &room_key,
            room_id,
            SenderId::Joiner(client_id),
            1,
            RouteMetadataV1::FileFetchRequest { transfer_id },
            &SealedPayloadV1::FileFetchRequest {
                transfer_id,
                kind: FileFetchKindV1::Filename,
                text: "report.pdf".into(),
            },
        );
        let result = core.rooms.get_mut(&room_id).unwrap().route_attachment(
            SenderId::Joiner(client_id),
            &RouteMetadataV1::AttachmentAck {
                transfer_id,
                client_id: client(2),
                next_chunk_index: 0,
                credit_chunks: 1,
            },
            frame,
            now,
        );
        let failure = relay_failure(&result, "joiner client binding");
        assert_eq!(failure.code, ProtocolErrorCode::InvalidRole);
        assert!(failure.close_connection);
    }

    #[test]
    fn attachment_credit_lifecycle_relays_and_releases_the_slot() {
        let now = Instant::now();
        let mut core = BrokerCore::new(limits());
        let host = connect(&mut core, 1, now);
        let joiner = connect(&mut core, 2, now);
        let room_id = sid(1);
        let client_id = client(1);
        let bearer = token(1);
        let room_key = RoomKey::from_bytes([0x91; 32]);
        let transfer_id = TransferId::from_bytes([0x92; 16]);
        open(&mut core, host, room_id, &bearer, now);
        core.join_room(joiner, room_id, &bearer, client_id, now)
            .unwrap();
        mark_joiner_active(&mut core, room_id, client_id);

        let declared_size = u64::try_from(BULK_CHUNK_MAX_BYTES).unwrap() + 1;
        let (offer_envelope, offer_frame) = sealed_frame(
            &room_key,
            room_id,
            SenderId::Joiner(client_id),
            1,
            RouteMetadataV1::AttachmentOffer {
                transfer_id,
                declared_size,
            },
            &SealedPayloadV1::AttachmentOffer {
                transfer_id,
                kind: AttachmentKindV1::File,
                declared_size,
                display_name: "protected.txt".into(),
                mime: Some("text/plain".into()),
            },
        );
        let offered = core
            .accept_sealed(joiner, &offer_envelope, offer_frame, now)
            .unwrap();
        assert_eq!(offered.attachment_started.len(), 1);
        assert_eq!(core.attachment_inflight_count(), 1);

        let (ack_envelope, ack_frame) = sealed_frame(
            &room_key,
            room_id,
            SenderId::Host,
            1,
            RouteMetadataV1::AttachmentAck {
                transfer_id,
                client_id,
                next_chunk_index: 0,
                credit_chunks: 2,
            },
            &SealedPayloadV1::AttachmentAck {
                transfer_id,
                next_chunk_index: 0,
                credit_chunks: 2,
            },
        );
        core.accept_sealed(host, &ack_envelope, ack_frame, now)
            .unwrap();

        for (route_seq, chunk_index, bytes) in
            [(1, 0, vec![0xA1; BULK_CHUNK_MAX_BYTES]), (2, 1, vec![0xA2])]
        {
            let plaintext_len = u32::try_from(bytes.len()).unwrap();
            let (chunk_envelope, chunk_frame) = sealed_frame(
                &room_key,
                room_id,
                SenderId::Joiner(client_id),
                route_seq,
                RouteMetadataV1::AttachmentChunk {
                    transfer_id,
                    client_id,
                    chunk_index,
                    plaintext_len,
                },
                &SealedPayloadV1::AttachmentChunk {
                    transfer_id,
                    chunk_index,
                    bytes,
                },
            );
            let relayed = core
                .accept_sealed(joiner, &chunk_envelope, chunk_frame, now)
                .unwrap();
            assert!(matches!(
                relayed.deliveries.as_slice(),
                [RelayDelivery::Binary {
                    priority: RelayPriority::Bulk,
                    ..
                }]
            ));
        }

        let (final_ack_envelope, final_ack_frame) = sealed_frame(
            &room_key,
            room_id,
            SenderId::Host,
            2,
            RouteMetadataV1::AttachmentAck {
                transfer_id,
                client_id,
                next_chunk_index: 2,
                credit_chunks: 0,
            },
            &SealedPayloadV1::AttachmentAck {
                transfer_id,
                next_chunk_index: 2,
                credit_chunks: 0,
            },
        );
        core.accept_sealed(host, &final_ack_envelope, final_ack_frame, now)
            .unwrap();

        let (finish_envelope, finish_frame) = sealed_frame(
            &room_key,
            room_id,
            SenderId::Joiner(client_id),
            1,
            RouteMetadataV1::AttachmentFinish {
                transfer_id,
                client_id,
            },
            &SealedPayloadV1::AttachmentFinish {
                transfer_id,
                total_size: declared_size,
                total_chunks: 2,
                sha256: [0x93; 32],
            },
        );
        core.accept_sealed(joiner, &finish_envelope, finish_frame, now)
            .unwrap();

        let (result_envelope, result_frame) = sealed_frame(
            &room_key,
            room_id,
            SenderId::Host,
            1,
            RouteMetadataV1::AttachmentResult {
                transfer_id,
                client_id,
            },
            &SealedPayloadV1::AttachmentResult {
                transfer_id,
                result: AttachmentResultV1::Accepted {
                    reference: "@.muxdock/upload/protected.txt".into(),
                },
            },
        );
        let completed = core
            .accept_sealed(host, &result_envelope, result_frame, now)
            .unwrap();
        assert_eq!(completed.attachment_completed.len(), 1);
        assert_eq!(core.attachment_inflight_count(), 0);
    }

    #[test]
    fn large_attachment_offers_respect_lower_broker_limits_without_closing_sessions() {
        for limit in [20 * 1024 * 1024, ATTACHMENT_MAX_BYTES] {
            let now = Instant::now();
            let mut limits = limits();
            limits.attachment_max_bytes = limit;
            let mut core = BrokerCore::new(limits);
            let host = connect(&mut core, 1, now);
            let joiner = connect(&mut core, 2, now);
            let room_id = sid(1);
            let client_id = client(1);
            let bearer = token(1);
            open(&mut core, host, room_id, &bearer, now);
            core.join_room(joiner, room_id, &bearer, client_id, now)
                .unwrap();
            mark_joiner_active(&mut core, room_id, client_id);
            let transfer_id = TransferId::from_bytes([0x92; 16]);
            let declared_size = 34_638 * 1024;
            let (envelope, frame) = sealed_frame(
                &RoomKey::from_bytes([0x91; 32]),
                room_id,
                SenderId::Joiner(client_id),
                1,
                RouteMetadataV1::AttachmentOffer {
                    transfer_id,
                    declared_size,
                },
                &SealedPayloadV1::AttachmentOffer {
                    transfer_id,
                    kind: AttachmentKindV1::File,
                    declared_size,
                    display_name: "02.mp4".into(),
                    mime: Some("video/mp4".into()),
                },
            );
            let result = core.accept_sealed(joiner, &envelope, frame, now).unwrap();
            if declared_size > limit {
                assert_eq!(
                    result.responses,
                    vec![(joiner, ProtocolErrorCode::AttachmentTooLarge)]
                );
                assert_eq!(core.attachment_inflight_count(), 0);
                assert!(result.deliveries.is_empty());
            } else {
                assert!(result.responses.is_empty());
                assert_eq!(result.attachment_started.len(), 1);
                assert_eq!(core.attachment_inflight_count(), 1);
            }
            assert!(core.connection_binding(host).is_some());
            assert!(core.connection_binding(joiner).is_some());
        }
    }

    #[test]
    fn attachment_chunk_before_credit_aborts_only_that_transfer() {
        let now = Instant::now();
        let mut core = BrokerCore::new(limits());
        let host = connect(&mut core, 1, now);
        let joiner = connect(&mut core, 2, now);
        let room_id = sid(1);
        let client_id = client(1);
        let transfer_id = TransferId::from_bytes([0xA2; 16]);
        let bearer = token(1);
        let room_key = RoomKey::from_bytes([0xA1; 32]);
        open(&mut core, host, room_id, &bearer, now);
        core.join_room(joiner, room_id, &bearer, client_id, now)
            .unwrap();
        mark_joiner_active(&mut core, room_id, client_id);

        let (offer_envelope, offer_frame) = sealed_frame(
            &room_key,
            room_id,
            SenderId::Joiner(client_id),
            1,
            RouteMetadataV1::AttachmentOffer {
                transfer_id,
                declared_size: 1,
            },
            &SealedPayloadV1::AttachmentOffer {
                transfer_id,
                kind: AttachmentKindV1::Image,
                declared_size: 1,
                display_name: "protected.png".into(),
                mime: Some("image/png".into()),
            },
        );
        core.accept_sealed(joiner, &offer_envelope, offer_frame, now)
            .unwrap();

        let (chunk_envelope, chunk_frame) = sealed_frame(
            &room_key,
            room_id,
            SenderId::Joiner(client_id),
            1,
            RouteMetadataV1::AttachmentChunk {
                transfer_id,
                client_id,
                chunk_index: 0,
                plaintext_len: 1,
            },
            &SealedPayloadV1::AttachmentChunk {
                transfer_id,
                chunk_index: 0,
                bytes: vec![1],
            },
        );
        let aborted = core
            .accept_sealed(joiner, &chunk_envelope, chunk_frame, now)
            .unwrap();
        assert_eq!(
            aborted.responses,
            vec![(joiner, ProtocolErrorCode::AttachmentProtocolError)]
        );
        assert_eq!(aborted.attachment_aborts.len(), 1);
        assert_eq!(
            aborted.attachment_aborts[0].reason,
            AttachmentAbortReason::InvalidChunk
        );
        assert_eq!(core.attachment_inflight_count(), 0);
        assert!(core.room(room_id).is_some());
        assert!(core.connection_binding(host).is_some());
        assert!(core.connection_binding(joiner).is_some());
    }

    /// 2026-12-01: the host had every chunk and was still copying the file to
    /// the shared session's SSH host when the 30 s idle timeout fired. The
    /// viewer saw "timed out" while the file arrived (ADR-0259).
    #[test]
    fn a_receiver_filing_a_complete_attachment_gets_the_result_window() {
        let now = Instant::now();
        let mut core = BrokerCore::new(limits());
        let host = connect(&mut core, 1, now);
        let joiner = connect(&mut core, 2, now);
        let room_id = sid(1);
        let client_id = client(1);
        let bearer = token(1);
        open(&mut core, host, room_id, &bearer, now);
        core.join_room(joiner, room_id, &bearer, client_id, now)
            .unwrap();
        mark_joiner_active(&mut core, room_id, client_id);
        install_test_transfer(
            &mut core,
            room_id,
            client_id,
            AttachmentTransferDirection::JoinerToHost,
            AttachmentTransferPhase::AwaitingResult,
            now,
        );
        let expire = |core: &mut BrokerCore, after: Duration| {
            core.expire(
                now + after,
                Duration::from_hours(1),
                Duration::from_hours(1),
                Duration::from_hours(1),
                Duration::from_secs(30),
            )
        };

        let filing = expire(&mut core, Duration::from_secs(31));
        assert!(filing.attachment_timeouts.is_empty());
        assert_eq!(core.attachment_inflight_count(), 1);

        let gone = expire(
            &mut core,
            ATTACHMENT_RESULT_TIMEOUT + Duration::from_secs(1),
        );
        assert_eq!(gone.attachment_timeouts.len(), 1);
        assert_eq!(
            gone.attachment_timeouts[0].reason,
            AttachmentAbortReason::Timeout
        );
        assert_eq!(core.attachment_inflight_count(), 0);
    }

    #[test]
    fn attachment_idle_timeout_releases_slot_without_disconnecting_members() {
        let now = Instant::now();
        let mut core = BrokerCore::new(limits());
        let host = connect(&mut core, 1, now);
        let joiner = connect(&mut core, 2, now);
        let room_id = sid(1);
        let client_id = client(1);
        let transfer_id = TransferId::from_bytes([0xB2; 16]);
        let bearer = token(1);
        let room_key = RoomKey::from_bytes([0xB1; 32]);
        open(&mut core, host, room_id, &bearer, now);
        core.join_room(joiner, room_id, &bearer, client_id, now)
            .unwrap();
        mark_joiner_active(&mut core, room_id, client_id);

        let (offer_envelope, offer_frame) = sealed_frame(
            &room_key,
            room_id,
            SenderId::Joiner(client_id),
            1,
            RouteMetadataV1::AttachmentOffer {
                transfer_id,
                declared_size: 1,
            },
            &SealedPayloadV1::AttachmentOffer {
                transfer_id,
                kind: AttachmentKindV1::File,
                declared_size: 1,
                display_name: "private.bin".into(),
                mime: None,
            },
        );
        core.accept_sealed(joiner, &offer_envelope, offer_frame, now)
            .unwrap();

        let expired = core.expire(
            now + Duration::from_secs(31),
            Duration::from_mins(1),
            Duration::from_mins(1),
            Duration::from_mins(1),
            Duration::from_secs(30),
        );
        assert_eq!(expired.attachment_timeouts.len(), 1);
        assert_eq!(
            expired.attachment_timeouts[0].reason,
            AttachmentAbortReason::Timeout
        );
        assert_eq!(core.attachment_inflight_count(), 0);
        assert!(core.connection_binding(host).is_some());
        assert!(core.connection_binding(joiner).is_some());
    }
}
