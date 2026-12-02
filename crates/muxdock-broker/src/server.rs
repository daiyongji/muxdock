//! Axum WebSocket transport for the in-memory broker core.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    future::{self, Future, IntoFuture},
    io,
    net::{IpAddr, SocketAddr},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant, SystemTime},
};

use axum::{
    Router,
    extract::{
        ConnectInfo, State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
    serve::ListenerExt,
};
use bytes::Bytes;
use futures_util::{
    SinkExt, StreamExt,
    stream::{SplitSink, SplitStream},
};
use muxdock_share_proto::{
    SEALED_FRAME_MAX_BYTES,
    control::{self, ControlFrameV1},
    error::{BootstrapFailureReason, ProtocolErrorCode, RoomCloseReason},
    ids::{ClientId, HostResumeToken, JoinToken, SessionId},
    payload::{TerminalSeq, ValidationError},
    sealed::{self, EnvelopeError},
};
use serde::Serialize;
use tokio::{
    net::TcpListener,
    sync::{Mutex, OwnedSemaphorePermit, Semaphore, mpsc, watch},
    time::{self, Instant as TokioInstant, MissedTickBehavior},
};

use crate::{
    budget::{RelayFrame, RelayMemoryBudget},
    config::BrokerConfig,
    core::{
        AttachmentAbortOutcome, AttachmentCompletedOutcome, AttachmentStartedOutcome,
        BootstrapTimeoutOutcome, BrokerCore, ConnectionBinding, ConnectionId, CoreLimits,
        DisconnectOutcome, ExpirationOutcome, HostResumeTokenDigest, HostSuspendedOutcome,
        JoinTokenDigest, JoinerLeftOutcome, RelayDelivery, RelayDisconnect, RelayFailure,
        RelayOutcome, RelayOverflowPolicy, RelayPresence, RelayPriority, RoomTeardown,
        RoomTrafficStatus,
    },
    events::{self, EventDetail},
    metrics::{
        BackpressureAction, BootstrapResult, BrokerGauges, BrokerMetrics, ConnectionRole,
        RateLimitScope, RelayTrafficSnapshot,
    },
    rate_limit::{BucketLimit, SourceRateConfig, SourceRateLimiter},
    source::source_key,
    state,
};

const REAPER_INTERVAL: Duration = Duration::from_millis(250);

#[derive(Debug)]
enum ControlOutbound {
    Control(ControlFrameV1),
    Close(ControlFrameV1),
}

#[derive(Debug, Clone)]
enum ShutdownOutbound {
    Socket,
    Room(ControlFrameV1),
}

#[derive(Debug)]
struct Delivery {
    connection_id: ConnectionId,
    outbound: ControlOutbound,
}

impl Delivery {
    fn control(connection_id: ConnectionId, frame: ControlFrameV1) -> Self {
        Self {
            connection_id,
            outbound: ControlOutbound::Control(frame),
        }
    }

    fn close(connection_id: ConnectionId, frame: ControlFrameV1) -> Self {
        Self {
            connection_id,
            outbound: ControlOutbound::Close(frame),
        }
    }
}

enum DataItem {
    Binary(RelayFrame),
    Activate { sid: SessionId, client_id: ClientId },
}

struct QueuedData {
    item: DataItem,
    frame_permit: Option<OwnedSemaphorePermit>,
    byte_permit: Option<OwnedSemaphorePermit>,
}

#[derive(Debug, Clone)]
struct Peer {
    control: mpsc::Sender<ControlOutbound>,
    shutdown: watch::Sender<Option<ShutdownOutbound>>,
    data: mpsc::Sender<QueuedData>,
    bulk: mpsc::Sender<QueuedData>,
    data_frame_slots: Arc<Semaphore>,
    data_byte_slots: Arc<Semaphore>,
}

impl Peer {
    fn try_send_binary(&self, frame: RelayFrame, priority: RelayPriority) -> bool {
        let Ok(byte_count) = u32::try_from(frame.len()) else {
            return false;
        };
        let Ok(frame_permit) = self.data_frame_slots.clone().try_acquire_owned() else {
            return false;
        };
        let Ok(byte_permit) = self
            .data_byte_slots
            .clone()
            .try_acquire_many_owned(byte_count)
        else {
            return false;
        };
        let sender = match priority {
            RelayPriority::Normal => &self.data,
            RelayPriority::Bulk => &self.bulk,
        };
        sender
            .try_send(QueuedData {
                item: DataItem::Binary(frame),
                frame_permit: Some(frame_permit),
                byte_permit: Some(byte_permit),
            })
            .is_ok()
    }

    fn try_send_activation(&self, sid: SessionId, client_id: ClientId) -> bool {
        self.data
            .try_send(QueuedData {
                item: DataItem::Activate { sid, client_id },
                frame_permit: None,
                byte_permit: None,
            })
            .is_ok()
    }
}

struct RegisteredPeer {
    control: mpsc::Receiver<ControlOutbound>,
    data: mpsc::Receiver<QueuedData>,
    bulk: mpsc::Receiver<QueuedData>,
    shutdown: watch::Receiver<Option<ShutdownOutbound>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HandleOutcome {
    Continue,
    Bound,
    Terminate(ProtocolErrorCode),
}

struct BrokerRuntime {
    config: BrokerConfig,
    started_at: Instant,
    core: Mutex<BrokerCore>,
    peers: Mutex<HashMap<ConnectionId, Peer>>,
    sealed_dispatch: Mutex<()>,
    relay_memory: Arc<RelayMemoryBudget>,
    source_rates: Mutex<SourceRateLimiter>,
    connection_slots: Arc<Semaphore>,
    next_connection_id: AtomicU64,
    metrics: BrokerMetrics,
    lifecycle_gate: Mutex<()>,
    shutting_down: AtomicBool,
    shutdown_sender: watch::Sender<bool>,
}

#[derive(Debug, Serialize)]
struct TrafficReport {
    schema_version: u8,
    accounting: &'static str,
    process_uptime_ms: u64,
    totals: RelayTrafficSnapshot,
    active_sessions: Vec<SessionTrafficReport>,
}

#[derive(Debug, Serialize)]
struct SessionTrafficReport {
    sid: SessionId,
    duration_ms: u64,
    host_suspended: bool,
    joiners_connected: usize,
    traffic: RelayTrafficSnapshot,
}

impl From<RoomTrafficStatus> for SessionTrafficReport {
    fn from(status: RoomTrafficStatus) -> Self {
        Self {
            sid: status.sid,
            duration_ms: duration_millis(status.duration),
            host_suspended: status.host_suspended,
            joiners_connected: status.joiners_connected,
            traffic: status.traffic,
        }
    }
}

impl BrokerRuntime {
    fn new(config: BrokerConfig) -> Self {
        let (shutdown_sender, _) = watch::channel(false);
        let max_connections = config.limits.max_connections;
        let max_buffered_relay_bytes_total = config.limits.max_buffered_relay_bytes_total;
        let source_rate_config = SourceRateConfig {
            open: BucketLimit {
                per_minute: config.limits.open_rate_per_minute,
                burst: config.limits.open_rate_burst,
            },
            join: BucketLimit {
                per_minute: config.limits.join_rate_per_minute,
                burst: config.limits.join_rate_burst,
            },
            failed_join: BucketLimit {
                per_minute: config.limits.failed_join_rate_per_minute,
                burst: config.limits.failed_join_rate_burst,
            },
            max_sources: config.limits.source_rate_state_capacity,
            idle_ttl: config.limits.source_rate_state_ttl(),
        };
        let limits = CoreLimits {
            max_connections,
            max_rooms: config.limits.max_rooms,
            max_connections_per_source: config.limits.max_connections_per_source,
            max_rooms_per_source: config.limits.max_rooms_per_source,
            max_joiners_per_room: config.limits.max_joiners_per_room,
            bootstrap_max_frames: config.limits.data_queue_frames,
            bootstrap_max_bytes: config.limits.data_queue_bytes,
            attachment_max_bytes: config.limits.attachment_max_bytes,
            attachment_credit_chunks: config.limits.attachment_credit_chunks,
        };
        Self {
            config,
            started_at: Instant::now(),
            core: Mutex::new(BrokerCore::new(limits)),
            peers: Mutex::new(HashMap::new()),
            sealed_dispatch: Mutex::new(()),
            relay_memory: Arc::new(RelayMemoryBudget::new(max_buffered_relay_bytes_total)),
            source_rates: Mutex::new(SourceRateLimiter::new(source_rate_config)),
            connection_slots: Arc::new(Semaphore::new(max_connections)),
            next_connection_id: AtomicU64::new(1),
            metrics: BrokerMetrics::default(),
            lifecycle_gate: Mutex::new(()),
            shutting_down: AtomicBool::new(false),
            shutdown_sender,
        }
    }

    async fn traffic_report(&self, now: Instant) -> TrafficReport {
        let active_sessions = self
            .core
            .lock()
            .await
            .traffic_statuses(now)
            .into_iter()
            .map(SessionTrafficReport::from)
            .collect();
        TrafficReport {
            schema_version: 1,
            accounting: "successfully_queued_sealed_websocket_binary_payload_bytes",
            process_uptime_ms: duration_millis(
                now.checked_duration_since(self.started_at)
                    .unwrap_or_default(),
            ),
            totals: self.metrics.relay_traffic(),
            active_sessions,
        }
    }

    fn allocate_connection_id(&self) -> ConnectionId {
        ConnectionId::new(self.next_connection_id.fetch_add(1, Ordering::Relaxed))
    }

    fn is_shutting_down(&self) -> bool {
        self.shutting_down.load(Ordering::Acquire)
    }

    fn subscribe_shutdown(&self) -> watch::Receiver<bool> {
        self.shutdown_sender.subscribe()
    }

    async fn begin_shutdown(&self) {
        if self.shutting_down.swap(true, Ordering::AcqRel) {
            return;
        }
        let _lifecycle_guard = self.lifecycle_gate.lock().await;
        let now = Instant::now();
        let (saved, teardowns) = {
            let mut core = self.core.lock().await;
            let saved = self.save_rooms(&core, now);
            let teardowns = core.shutdown(now);
            drop(core);
            (saved, teardowns)
        };
        let mut closed_frames = HashMap::new();
        for teardown in teardowns {
            // A saved room's members only lose their socket, as on a network
            // drop: hosts resume into the next process and viewers rejoin.
            if saved.contains(&teardown.sid) {
                continue;
            }
            self.observe_teardown(&teardown);
            let frame = ControlFrameV1::Closed {
                sid: teardown.sid,
                reason: RoomCloseReason::BrokerShutdown,
            };
            for connection_id in teardown.all_connections() {
                closed_frames.insert(connection_id, frame.clone());
            }
        }

        let peers = std::mem::take(&mut *self.peers.lock().await);
        for (connection_id, peer) in peers {
            let outbound = closed_frames
                .remove(&connection_id)
                .map_or(ShutdownOutbound::Socket, ShutdownOutbound::Room);
            let _previous = peer.shutdown.send_replace(Some(outbound));
        }
        let _was_shutting_down = self.shutdown_sender.send_replace(true);
    }

    /// Save every resumable room before shutdown and return their ids
    /// (ADR-0254). Nothing is saved without `state_path` or when writing
    /// fails; those rooms close as before.
    fn save_rooms(&self, core: &BrokerCore, now: Instant) -> HashSet<SessionId> {
        let Some(path) = self.config.server.state_path.as_deref() else {
            return HashSet::new();
        };
        let rooms = core.saved_rooms(now);
        let sids: HashSet<_> = rooms.iter().map(|room| room.sid).collect();
        match state::save(path, rooms, SystemTime::now()) {
            Ok(()) => {
                events::emit(EventDetail::RoomsSaved { rooms: sids.len() });
                sids
            }
            Err(error) => {
                eprintln!("muxdock-broker could not save its rooms, closing them: {error}");
                HashSet::new()
            }
        }
    }

    /// Bring back the rooms the previous process saved (ADR-0254).
    async fn restore_rooms(&self) {
        let Some(path) = self.config.server.state_path.as_deref() else {
            return;
        };
        match state::take(path, SystemTime::now()) {
            Ok(None) => {}
            Ok(Some((rooms, offline))) => {
                let saved = rooms.len();
                let restored = self.core.lock().await.restore_rooms(
                    rooms,
                    offline,
                    self.config.limits.host_reconnect_grace(),
                    Instant::now(),
                );
                events::emit(EventDetail::RoomsRestored {
                    rooms: restored,
                    dropped: saved.saturating_sub(restored),
                    offline_ms: duration_millis(offline),
                });
            }
            Err(error) => eprintln!("muxdock-broker could not restore saved rooms: {error}"),
        }
    }

    async fn metric_gauges(&self) -> BrokerGauges {
        let core = self.core.lock().await;
        BrokerGauges {
            ws_connections_open: self
                .config
                .limits
                .max_connections
                .saturating_sub(self.connection_slots.available_permits()),
            rooms_open: core.room_count(),
            joiners_connected: core.joiner_count(),
            attachment_inflight: core.attachment_inflight_count(),
            buffered_relay_bytes: self.relay_memory.used_bytes(),
        }
    }

    async fn connection_role(&self, connection_id: ConnectionId) -> ConnectionRole {
        binding_role(self.core.lock().await.connection_binding(connection_id))
    }

    fn observe_attachment_abort(&self, abort: &AttachmentAbortOutcome) {
        self.metrics.attachment_aborted(abort.reason);
        events::emit(EventDetail::AttachmentAborted {
            sid: abort.sid,
            client_id: abort.client_id,
            transfer_id: abort.transfer_id,
            reason: abort.reason,
            bytes: abort.bytes_seen,
            duration_ms: duration_millis(abort.duration),
        });
    }

    fn observe_teardown(&self, teardown: &RoomTeardown) {
        if teardown.reason == RoomCloseReason::HostDisconnected {
            events::emit(EventDetail::HostDisconnected {
                sid: teardown.sid,
                conn_id: events::conn_id(teardown.host_connection_id),
            });
        }
        self.metrics.room_closed(teardown.reason);
        events::emit(EventDetail::RoomClosed {
            sid: teardown.sid,
            reason: teardown.reason,
            duration_ms: duration_millis(teardown.duration),
            traffic: teardown.traffic,
        });
        for abort in &teardown.attachment_aborts {
            self.observe_attachment_abort(abort);
        }
    }

    fn observe_joiner_left(&self, left: &JoinerLeftOutcome) {
        if let Some(abort) = &left.attachment_abort {
            self.observe_attachment_abort(abort);
        }
    }

    fn observe_host_suspended(&self, suspended: &HostSuspendedOutcome) {
        events::emit(EventDetail::HostDisconnected {
            sid: suspended.sid,
            conn_id: events::conn_id(suspended.host_connection_id),
        });
        for abort in &suspended.attachment_aborts {
            self.observe_attachment_abort(abort);
        }
    }

    fn observe_disconnect(&self, outcome: &DisconnectOutcome) {
        match outcome {
            DisconnectOutcome::None => {}
            DisconnectOutcome::JoinerLeft(left) => self.observe_joiner_left(left),
            DisconnectOutcome::HostSuspended(suspended) => {
                self.observe_host_suspended(suspended);
            }
            DisconnectOutcome::RoomClosed(teardown) => self.observe_teardown(teardown),
        }
    }

    async fn dispatch_disconnect(&self, outcome: DisconnectOutcome) {
        self.observe_disconnect(&outcome);
        self.dispatch(disconnect_deliveries(outcome)).await;
    }

    async fn dispatch_teardown(&self, teardown: RoomTeardown) {
        self.observe_teardown(&teardown);
        self.dispatch(teardown_deliveries(&teardown)).await;
    }

    fn record_bootstrap_failure(
        &self,
        sid: SessionId,
        client_id: ClientId,
        code: ProtocolErrorCode,
    ) {
        let Some((result, reason)) = bootstrap_failure(code) else {
            return;
        };
        self.metrics.bootstrap(result);
        events::emit(EventDetail::BootstrapFailed {
            sid,
            client_id,
            reason,
        });
    }

    fn record_protocol_violation(&self, connection_id: ConnectionId, code: ProtocolErrorCode) {
        self.metrics.protocol_error(code);
        events::emit(EventDetail::ProtocolViolationDisconnect {
            conn_id: events::conn_id(connection_id),
            code,
        });
    }

    async fn record_fatal_disconnect(&self, connection_id: ConnectionId, code: ProtocolErrorCode) {
        let binding = self.core.lock().await.connection_binding(connection_id);
        if let Some(ConnectionBinding::Joiner { sid, client_id }) = binding {
            self.record_bootstrap_failure(sid, client_id, code);
        }
        if is_protocol_violation(code) {
            self.record_protocol_violation(connection_id, code);
        } else {
            self.metrics.protocol_error(code);
        }
    }

    async fn record_backpressure(&self, connection_id: ConnectionId, action: BackpressureAction) {
        let role = self.connection_role(connection_id).await;
        self.metrics.backpressure(action, role);
        events::emit(EventDetail::BackpressureAction {
            conn_id: events::conn_id(connection_id),
            action,
            conn_role: role,
        });
    }

    fn record_rate_limit(&self, connection_id: ConnectionId, scope: RateLimitScope) {
        self.metrics.rate_limited(scope);
        events::emit(EventDetail::RateLimitTriggered {
            conn_id: events::conn_id(connection_id),
            scope,
        });
    }

    async fn register(
        &self,
        connection_id: ConnectionId,
        source: IpAddr,
    ) -> Result<RegisteredPeer, ProtocolErrorCode> {
        let _lifecycle_guard = self.lifecycle_gate.lock().await;
        if self.is_shutting_down() {
            return Err(ProtocolErrorCode::RoomClosed);
        }
        let (control_sender, control_receiver) =
            mpsc::channel(self.config.limits.control_queue_frames);
        let (shutdown_sender, shutdown_receiver) = watch::channel(None);
        let (data_sender, data_receiver) = mpsc::channel(self.config.limits.data_queue_frames + 1);
        let (bulk_sender, bulk_receiver) = mpsc::channel(self.config.limits.data_queue_frames);
        let peer = Peer {
            control: control_sender,
            shutdown: shutdown_sender,
            data: data_sender,
            bulk: bulk_sender,
            data_frame_slots: Arc::new(Semaphore::new(self.config.limits.data_queue_frames)),
            data_byte_slots: Arc::new(Semaphore::new(self.config.limits.data_queue_bytes)),
        };
        {
            let mut core = self.core.lock().await;
            let connected = core.connect(connection_id, source, Instant::now());
            let source_limited = connected == Err(ProtocolErrorCode::RateLimited)
                && core.source_connections_full(source);
            drop(core);
            if source_limited {
                self.record_rate_limit(connection_id, RateLimitScope::SourceConnections);
            }
            connected?;
        }
        if self
            .peers
            .lock()
            .await
            .insert(connection_id, peer)
            .is_some()
        {
            let _ = self
                .core
                .lock()
                .await
                .disconnect(connection_id, Instant::now());
            return Err(ProtocolErrorCode::InternalError);
        }
        Ok(RegisteredPeer {
            control: control_receiver,
            data: data_receiver,
            bulk: bulk_receiver,
            shutdown: shutdown_receiver,
        })
    }

    #[allow(clippy::too_many_lines)] // Strict control dispatch keeps role checks auditable.
    async fn handle_control(
        &self,
        connection_id: ConnectionId,
        source: IpAddr,
        frame: ControlFrameV1,
    ) -> HandleOutcome {
        if frame.validate_protocol().is_err() {
            return HandleOutcome::Terminate(ProtocolErrorCode::ProtocolMismatch);
        }
        match frame {
            ControlFrameV1::BridgeOpen { .. } => {
                if !self.allow_open(source).await {
                    self.record_rate_limit(connection_id, RateLimitScope::HostOpen);
                    self.send_rate_limited(connection_id).await;
                    return HandleOutcome::Continue;
                }
                self.handle_host_open(connection_id, source, false, true)
                    .await
            }
            ControlFrameV1::HostOpen { allow_input, .. } => {
                if !self.allow_open(source).await {
                    self.record_rate_limit(connection_id, RateLimitScope::HostOpen);
                    self.send_rate_limited(connection_id).await;
                    return HandleOutcome::Continue;
                }
                self.handle_host_open(connection_id, source, allow_input, false)
                    .await
            }
            ControlFrameV1::HostResume {
                sid,
                ref resume_token,
                last_terminal_seq,
                ..
            } => {
                if !self.allow_open(source).await {
                    self.record_rate_limit(connection_id, RateLimitScope::HostOpen);
                    self.send_rate_limited(connection_id).await;
                    return HandleOutcome::Continue;
                }
                self.handle_host_resume(connection_id, sid, resume_token, last_terminal_seq)
                    .await
            }
            ControlFrameV1::BridgeJoin { sid, ref token, .. } => {
                self.metrics.join_attempted();
                if !self.allow_join(source).await {
                    self.record_rate_limit(connection_id, RateLimitScope::Join);
                    self.metrics.join_rejected(ProtocolErrorCode::RateLimited);
                    self.send_rate_limited(connection_id).await;
                    return HandleOutcome::Continue;
                }
                self.handle_join(connection_id, source, sid, token, true)
                    .await
            }
            ControlFrameV1::Join { sid, ref token, .. } => {
                self.metrics.join_attempted();
                if !self.allow_join(source).await {
                    self.record_rate_limit(connection_id, RateLimitScope::Join);
                    self.metrics.join_rejected(ProtocolErrorCode::RateLimited);
                    events::emit(EventDetail::JoinRejected {
                        sid,
                        conn_id: events::conn_id(connection_id),
                        code: ProtocolErrorCode::RateLimited,
                    });
                    self.send_rate_limited(connection_id).await;
                    return HandleOutcome::Continue;
                }
                self.handle_join(connection_id, source, sid, token, false)
                    .await
            }
            ControlFrameV1::Probe { sid, ref token, .. } => {
                self.handle_probe(connection_id, source, sid, token).await
            }
            ControlFrameV1::HostRotateInvite { sid } => {
                self.handle_host_rotate_invite(connection_id, sid).await
            }
            ControlFrameV1::HostClose { sid } => self.handle_host_close(connection_id, sid).await,
            ControlFrameV1::Ping => {
                self.core
                    .lock()
                    .await
                    .touch_connection(connection_id, Instant::now());
                self.dispatch([Delivery::control(connection_id, ControlFrameV1::Pong)])
                    .await;
                HandleOutcome::Continue
            }
            ControlFrameV1::Pong => {
                self.core
                    .lock()
                    .await
                    .touch_connection(connection_id, Instant::now());
                HandleOutcome::Continue
            }
            ControlFrameV1::HostOpenOk { .. }
            | ControlFrameV1::HostResumeOk { .. }
            | ControlFrameV1::HostRotateInviteOk { .. }
            | ControlFrameV1::ProbeOk { .. }
            | ControlFrameV1::JoinOk { .. }
            | ControlFrameV1::ViewerJoined { .. }
            | ControlFrameV1::ViewerLeft { .. }
            | ControlFrameV1::PresenceChanged { .. }
            | ControlFrameV1::Closed { .. }
            | ControlFrameV1::AttachmentAborted { .. }
            | ControlFrameV1::Error { .. } => {
                HandleOutcome::Terminate(ProtocolErrorCode::InvalidRole)
            }
        }
    }

    async fn allow_open(&self, source: IpAddr) -> bool {
        let allowed = self
            .source_rates
            .lock()
            .await
            .allow_open(source, Instant::now());
        allowed && self.relay_memory.available_bytes() >= SEALED_FRAME_MAX_BYTES
    }

    async fn allow_join(&self, source: IpAddr) -> bool {
        if self.relay_memory.available_bytes() < SEALED_FRAME_MAX_BYTES {
            return false;
        }
        let now = Instant::now();
        self.source_rates.lock().await.allow_join(source, now)
    }

    async fn refund_failed_join(&self, source: IpAddr) {
        self.source_rates
            .lock()
            .await
            .refund_failed_join(source, Instant::now());
    }

    async fn send_rate_limited(&self, connection_id: ConnectionId) {
        self.dispatch([Delivery::control(
            connection_id,
            ControlFrameV1::Error {
                code: ProtocolErrorCode::RateLimited,
            },
        )])
        .await;
    }

    async fn handle_host_open(
        &self,
        connection_id: ConnectionId,
        source: IpAddr,
        allow_input: bool,
        bridge: bool,
    ) -> HandleOutcome {
        let Ok(sid) = SessionId::generate() else {
            return HandleOutcome::Terminate(ProtocolErrorCode::InternalError);
        };
        let Ok(token) = JoinToken::generate() else {
            return HandleOutcome::Terminate(ProtocolErrorCode::InternalError);
        };
        let Ok(resume_token) = HostResumeToken::generate() else {
            return HandleOutcome::Terminate(ProtocolErrorCode::InternalError);
        };
        let now = Instant::now();
        let result = {
            let mut core = self.core.lock().await;
            let result = if bridge {
                core.open_bridge_room(
                    connection_id,
                    sid,
                    JoinTokenDigest::from_token(&token),
                    HostResumeTokenDigest::from_token(&resume_token),
                    now,
                )
            } else {
                core.open_room(
                    connection_id,
                    sid,
                    JoinTokenDigest::from_token(&token),
                    HostResumeTokenDigest::from_token(&resume_token),
                    allow_input,
                    now,
                )
            };
            let source_limited = matches!(result, Err(ProtocolErrorCode::RateLimited))
                && core.source_rooms_full(source);
            drop(core);
            if source_limited {
                self.record_rate_limit(connection_id, RateLimitScope::SourceRooms);
            }
            result
        };
        match result {
            Ok(_) => {
                self.metrics.host_opened();
                events::emit(EventDetail::HostRoomOpened {
                    sid,
                    conn_id: events::conn_id(connection_id),
                });
                self.dispatch([Delivery::control(
                    connection_id,
                    ControlFrameV1::HostOpenOk {
                        sid,
                        token,
                        resume_token,
                        attachment_credit_chunks: self.config.limits.attachment_credit_chunks,
                    },
                )])
                .await;
                HandleOutcome::Bound
            }
            Err(code) => HandleOutcome::Terminate(code),
        }
    }

    async fn handle_host_resume(
        &self,
        connection_id: ConnectionId,
        sid: SessionId,
        resume_token: &HostResumeToken,
        last_terminal_seq: TerminalSeq,
    ) -> HandleOutcome {
        let result = self.core.lock().await.resume_room(
            connection_id,
            sid,
            resume_token,
            last_terminal_seq,
            Instant::now(),
        );
        match result {
            Ok(outcome) => {
                if let Some(displaced) = outcome.displaced {
                    self.observe_host_suspended(&displaced);
                    self.dispatch(host_takeover_deliveries(&displaced)).await;
                }
                self.metrics.host_resumed();
                events::emit(EventDetail::HostResumed {
                    sid,
                    conn_id: events::conn_id(connection_id),
                });
                self.dispatch([Delivery::control(
                    connection_id,
                    ControlFrameV1::HostResumeOk {
                        sid,
                        attachment_credit_chunks: self.config.limits.attachment_credit_chunks,
                    },
                )])
                .await;
                HandleOutcome::Bound
            }
            Err(code) => HandleOutcome::Terminate(code),
        }
    }

    async fn handle_join(
        &self,
        connection_id: ConnectionId,
        source: IpAddr,
        sid: SessionId,
        token: &JoinToken,
        bridge: bool,
    ) -> HandleOutcome {
        let Ok(client_id) = ClientId::generate() else {
            self.refund_failed_join(source).await;
            return HandleOutcome::Terminate(ProtocolErrorCode::InternalError);
        };
        let result = if bridge {
            self.core.lock().await.join_bridge_room(
                connection_id,
                sid,
                token,
                client_id,
                Instant::now(),
            )
        } else {
            self.core
                .lock()
                .await
                .join_room(connection_id, sid, token, client_id, Instant::now())
        };
        let outcome = match result {
            Ok(outcome) => {
                self.refund_failed_join(source).await;
                self.metrics.join_succeeded();
                events::emit(EventDetail::JoinAccepted {
                    sid,
                    conn_id: events::conn_id(connection_id),
                    client_id: outcome.client_id,
                });
                outcome
            }
            Err(code) => {
                if !is_failed_join(code) {
                    self.refund_failed_join(source).await;
                }
                self.metrics.join_rejected(code);
                events::emit(EventDetail::JoinRejected {
                    sid,
                    conn_id: events::conn_id(connection_id),
                    code,
                });
                self.dispatch([Delivery::control(
                    connection_id,
                    ControlFrameV1::Error { code },
                )])
                .await;
                return HandleOutcome::Continue;
            }
        };

        let mut deliveries = Vec::with_capacity(outcome.member_connections.len() + 2);
        deliveries.push(Delivery::control(
            connection_id,
            ControlFrameV1::JoinOk {
                sid,
                client_id,
                attachment_credit_chunks: self.config.limits.attachment_credit_chunks,
            },
        ));
        deliveries.push(Delivery::control(
            outcome.host_connection_id,
            ControlFrameV1::ViewerJoined { sid, client_id },
        ));
        for member in outcome.member_connections {
            deliveries.push(Delivery::control(
                member,
                ControlFrameV1::PresenceChanged {
                    sid,
                    clients: outcome.presence.clone(),
                },
            ));
        }
        self.dispatch(deliveries).await;
        HandleOutcome::Bound
    }

    async fn handle_probe(
        &self,
        connection_id: ConnectionId,
        source: IpAddr,
        sid: SessionId,
        token: &JoinToken,
    ) -> HandleOutcome {
        if self.relay_memory.available_bytes() < SEALED_FRAME_MAX_BYTES {
            self.record_rate_limit(connection_id, RateLimitScope::Join);
            self.send_rate_limited(connection_id).await;
            return HandleOutcome::Continue;
        }

        // Keep admission and the synchronous core check in one rate-limit
        // critical section. This lets several valid automatic probes from one
        // dialog return their reserved failed-join token before the next probe
        // arrives, while invalid probes still consume that stricter budget.
        let result = {
            let mut source_rates = self.source_rates.lock().await;
            let now = Instant::now();
            let result = if source_rates.allow_join(source, now) {
                let result = self.core.lock().await.probe_room(connection_id, sid, token);
                if !matches!(&result, Err(code) if is_failed_join(*code)) {
                    source_rates.refund_failed_join(source, Instant::now());
                }
                Some(result)
            } else {
                None
            };
            drop(source_rates);
            result
        };
        let Some(result) = result else {
            self.record_rate_limit(connection_id, RateLimitScope::Join);
            self.send_rate_limited(connection_id).await;
            return HandleOutcome::Continue;
        };
        match result {
            Ok(can_join) => {
                self.dispatch([Delivery::control(
                    connection_id,
                    ControlFrameV1::ProbeOk { sid, can_join },
                )])
                .await;
            }
            Err(code) => {
                self.dispatch([Delivery::control(
                    connection_id,
                    ControlFrameV1::Error { code },
                )])
                .await;
            }
        }
        HandleOutcome::Continue
    }

    async fn handle_host_rotate_invite(
        &self,
        connection_id: ConnectionId,
        sid: SessionId,
    ) -> HandleOutcome {
        let Ok(token) = JoinToken::generate() else {
            return HandleOutcome::Terminate(ProtocolErrorCode::InternalError);
        };
        let now = Instant::now();
        let result = self.core.lock().await.rotate_invite(
            connection_id,
            sid,
            JoinTokenDigest::from_token(&token),
            now,
        );
        match result {
            Ok(()) => {
                self.metrics.invite_rotated();
                events::emit(EventDetail::InviteRotated {
                    sid,
                    conn_id: events::conn_id(connection_id),
                });
                self.dispatch([Delivery::control(
                    connection_id,
                    ControlFrameV1::HostRotateInviteOk { sid, token },
                )])
                .await;
                HandleOutcome::Continue
            }
            Err(code) => HandleOutcome::Terminate(code),
        }
    }

    async fn handle_host_close(
        &self,
        connection_id: ConnectionId,
        sid: SessionId,
    ) -> HandleOutcome {
        let _relay_guard = self.sealed_dispatch.lock().await;
        let result = self.core.lock().await.close_room(
            connection_id,
            sid,
            RoomCloseReason::HostStopped,
            Instant::now(),
        );
        match result {
            Ok(teardown) => {
                self.dispatch_teardown(teardown).await;
                HandleOutcome::Continue
            }
            Err(code) => HandleOutcome::Terminate(code),
        }
    }

    async fn handle_binary(&self, connection_id: ConnectionId, frame: Bytes) -> HandleOutcome {
        let _relay_guard = self.sealed_dispatch.lock().await;
        let envelope = match sealed::decode(&frame) {
            Ok(envelope) => envelope,
            Err(error) => {
                let code = sealed_error_code(&error);
                if code == ProtocolErrorCode::AttachmentTooLarge {
                    self.dispatch([Delivery::control(
                        connection_id,
                        ControlFrameV1::Error { code },
                    )])
                    .await;
                    return HandleOutcome::Continue;
                }
                return HandleOutcome::Terminate(code);
            }
        };
        let Some(frame) = RelayFrame::try_new(frame, &self.relay_memory) else {
            let abort = self
                .core
                .lock()
                .await
                .abort_host_to_joiner_attachment_for_pressure(
                    connection_id,
                    &envelope,
                    Instant::now(),
                );
            if let Some(abort) = abort {
                self.record_backpressure(connection_id, BackpressureAction::AbortAttachment)
                    .await;
                if let Some((connection_id, code)) = abort.response {
                    self.dispatch([Delivery::control(
                        connection_id,
                        ControlFrameV1::Error { code },
                    )])
                    .await;
                }
                self.dispatch_attachment_abort(abort).await;
                return HandleOutcome::Continue;
            }
            return self.handle_relay_memory_pressure(connection_id).await;
        };
        let result =
            self.core
                .lock()
                .await
                .accept_sealed(connection_id, &envelope, frame, Instant::now());
        match result {
            Ok(outcome) => {
                self.dispatch_relay(outcome).await;
                HandleOutcome::Continue
            }
            Err(RelayFailure {
                code,
                close_connection: true,
            }) => HandleOutcome::Terminate(code),
            Err(RelayFailure {
                code,
                close_connection: false,
            }) => {
                self.dispatch([Delivery::control(
                    connection_id,
                    ControlFrameV1::Error { code },
                )])
                .await;
                HandleOutcome::Continue
            }
        }
    }

    async fn handle_relay_memory_pressure(&self, connection_id: ConnectionId) -> HandleOutcome {
        let binding = self.core.lock().await.connection_binding(connection_id);
        match binding {
            Some(ConnectionBinding::Host { sid }) => {
                self.record_backpressure(connection_id, BackpressureAction::CloseRoom)
                    .await;
                let teardown = self.core.lock().await.close_room(
                    connection_id,
                    sid,
                    RoomCloseReason::RelayBackpressure,
                    Instant::now(),
                );
                if let Ok(teardown) = teardown {
                    self.dispatch_teardown(teardown).await;
                }
                HandleOutcome::Continue
            }
            Some(ConnectionBinding::Joiner { .. }) => {
                let bridge_room = self
                    .core
                    .lock()
                    .await
                    .bridge_host_for_connection(connection_id);
                if let Some((sid, host_connection_id)) = bridge_room {
                    self.record_backpressure(connection_id, BackpressureAction::CloseRoom)
                        .await;
                    let teardown = self.core.lock().await.close_room(
                        host_connection_id,
                        sid,
                        RoomCloseReason::RelayBackpressure,
                        Instant::now(),
                    );
                    if let Ok(teardown) = teardown {
                        self.dispatch_teardown(teardown).await;
                    }
                    return HandleOutcome::Continue;
                }
                self.record_backpressure(connection_id, BackpressureAction::RejectSource)
                    .await;
                self.send_rate_limited(connection_id).await;
                HandleOutcome::Continue
            }
            Some(ConnectionBinding::Unauthenticated) | None => {
                HandleOutcome::Terminate(ProtocolErrorCode::InvalidRole)
            }
        }
    }

    fn observe_attachment_progress(
        &self,
        started: Vec<AttachmentStartedOutcome>,
        completed: Vec<AttachmentCompletedOutcome>,
    ) {
        for started in started {
            self.metrics.attachment_offered();
            events::emit(EventDetail::AttachmentOffered {
                sid: started.sid,
                client_id: started.client_id,
                transfer_id: started.transfer_id,
                bytes: started.declared_size,
            });
        }
        for completed in completed {
            // The protected result payload contains `ok`; the broker can only count it as unknown.
            self.metrics.attachment_result_unknown();
            events::emit(EventDetail::AttachmentCompleted {
                sid: completed.sid,
                client_id: completed.client_id,
                transfer_id: completed.transfer_id,
                bytes: completed.declared_size,
                duration_ms: duration_millis(completed.duration),
            });
        }
    }

    async fn disconnect_relay_targets(
        &self,
        disconnects: Vec<RelayDisconnect>,
    ) -> HashSet<ConnectionId> {
        let mut failed_targets = HashSet::new();
        for disconnect in disconnects {
            failed_targets.insert(disconnect.connection_id);
            let binding = self
                .core
                .lock()
                .await
                .connection_binding(disconnect.connection_id);
            if let Some(ConnectionBinding::Joiner { sid, client_id }) = binding {
                self.record_bootstrap_failure(sid, client_id, disconnect.code);
            }
            if is_protocol_violation(disconnect.code) {
                self.record_protocol_violation(disconnect.connection_id, disconnect.code);
            }
            self.terminate_peer(
                disconnect.connection_id,
                disconnect.code,
                RoomCloseReason::RelayBackpressure,
            )
            .await;
        }
        failed_targets
    }

    async fn dispatch_relay(&self, outcome: RelayOutcome) {
        let RelayOutcome {
            deliveries,
            disconnects,
            responses,
            attachment_started,
            attachment_completed,
            attachment_aborts,
        } = outcome;
        self.observe_attachment_progress(attachment_started, attachment_completed);
        self.dispatch(responses.into_iter().map(|(connection_id, code)| {
            Delivery::control(connection_id, ControlFrameV1::Error { code })
        }))
        .await;
        for abort in attachment_aborts {
            self.dispatch_attachment_abort(abort).await;
        }

        let mut failed_targets = self.disconnect_relay_targets(disconnects).await;

        for delivery in deliveries {
            match delivery {
                RelayDelivery::Binary {
                    connection_id,
                    frame,
                    direction,
                    traffic,
                    priority,
                    overflow,
                } => {
                    if failed_targets.contains(&connection_id) {
                        continue;
                    }
                    let frame_bytes = frame.len();
                    let queued = {
                        let peers = self.peers.lock().await;
                        peers
                            .get(&connection_id)
                            .is_some_and(|peer| peer.try_send_binary(frame, priority))
                    };
                    if queued {
                        self.metrics.relayed(direction, frame_bytes);
                        traffic.relayed(direction, frame_bytes);
                        continue;
                    }
                    let closes_target =
                        matches!(overflow, RelayOverflowPolicy::DisconnectSlowConsumer);
                    if self.handle_relay_overflow(connection_id, overflow).await {
                        return;
                    }
                    if closes_target {
                        failed_targets.insert(connection_id);
                    }
                }
                RelayDelivery::Activate {
                    connection_id,
                    sid,
                    client_id,
                } => {
                    if failed_targets.contains(&connection_id) {
                        continue;
                    }
                    let queued = {
                        let peers = self.peers.lock().await;
                        peers
                            .get(&connection_id)
                            .is_some_and(|peer| peer.try_send_activation(sid, client_id))
                    };
                    if queued {
                        continue;
                    }
                    failed_targets.insert(connection_id);
                    self.terminate_peer(
                        connection_id,
                        ProtocolErrorCode::SlowConsumer,
                        RoomCloseReason::RelayBackpressure,
                    )
                    .await;
                }
            }
        }
    }

    async fn handle_relay_overflow(
        &self,
        connection_id: ConnectionId,
        overflow: RelayOverflowPolicy,
    ) -> bool {
        match overflow {
            RelayOverflowPolicy::DisconnectSlowConsumer => {
                self.record_backpressure(connection_id, BackpressureAction::Disconnect)
                    .await;
                self.terminate_peer(
                    connection_id,
                    ProtocolErrorCode::SlowConsumer,
                    RoomCloseReason::RelayBackpressure,
                )
                .await;
                false
            }
            RelayOverflowPolicy::RejectSource {
                source_connection_id,
            } => {
                self.record_backpressure(connection_id, BackpressureAction::RejectSource)
                    .await;
                self.dispatch([Delivery::control(
                    source_connection_id,
                    ControlFrameV1::Error {
                        code: ProtocolErrorCode::HostCongested,
                    },
                )])
                .await;
                false
            }
            RelayOverflowPolicy::CloseRoom {
                host_connection_id,
                sid,
            } => {
                self.record_backpressure(connection_id, BackpressureAction::CloseRoom)
                    .await;
                let teardown = self.core.lock().await.close_room(
                    host_connection_id,
                    sid,
                    RoomCloseReason::RelayBackpressure,
                    Instant::now(),
                );
                if let Ok(teardown) = teardown {
                    self.dispatch_teardown(teardown).await;
                }
                true
            }
            RelayOverflowPolicy::AbortAttachment {
                sid,
                client_id,
                transfer_id,
                source_connection_id,
                reason,
                source_error,
            } => {
                self.record_backpressure(connection_id, BackpressureAction::AbortAttachment)
                    .await;
                let abort = self.core.lock().await.abort_attachment(
                    sid,
                    client_id,
                    transfer_id,
                    reason,
                    Some((source_connection_id, source_error)),
                    Instant::now(),
                );
                if let Some(abort) = abort {
                    if let Some((connection_id, code)) = abort.response {
                        self.dispatch([Delivery::control(
                            connection_id,
                            ControlFrameV1::Error { code },
                        )])
                        .await;
                    }
                    self.dispatch_attachment_abort(abort).await;
                } else {
                    self.dispatch([Delivery::control(
                        source_connection_id,
                        ControlFrameV1::Error { code: source_error },
                    )])
                    .await;
                }
                false
            }
        }
    }

    async fn dispatch_attachment_abort(&self, abort: AttachmentAbortOutcome) {
        self.observe_attachment_abort(&abort);
        let frame = ControlFrameV1::AttachmentAborted {
            sid: abort.sid,
            client_id: abort.client_id,
            transfer_id: abort.transfer_id,
            reason: abort.reason,
        };
        self.dispatch([
            Delivery::control(abort.host_connection_id, frame.clone()),
            Delivery::control(abort.joiner_connection_id, frame),
        ])
        .await;
    }

    async fn terminate_peer(
        &self,
        connection_id: ConnectionId,
        code: ProtocolErrorCode,
        host_reason: RoomCloseReason,
    ) {
        {
            let removed_peer = self.peers.lock().await.remove(&connection_id);
            if let Some(peer) = removed_peer {
                let _queued = peer
                    .control
                    .try_send(ControlOutbound::Close(ControlFrameV1::Error { code }));
            }
        }
        let outcome = self.core.lock().await.disconnect_with_host_reason(
            connection_id,
            Instant::now(),
            host_reason,
        );
        self.dispatch_disconnect(outcome).await;
    }

    async fn activate_joiner(
        &self,
        connection_id: ConnectionId,
        sid: SessionId,
        client_id: ClientId,
    ) -> bool {
        let presence = self.core.lock().await.activate_caught_up_joiner(
            connection_id,
            sid,
            client_id,
            Instant::now(),
        );
        let Some(presence) = presence else {
            return false;
        };
        self.metrics.bootstrap(BootstrapResult::Success);
        events::emit(EventDetail::BootstrapCompleted { sid, client_id });
        self.dispatch(relay_presence_deliveries(presence)).await;
        true
    }

    async fn finish_connection(&self, connection_id: ConnectionId) {
        self.peers.lock().await.remove(&connection_id);
        let outcome = self
            .core
            .lock()
            .await
            .disconnect(connection_id, Instant::now());
        self.dispatch_disconnect(outcome).await;
    }

    async fn reap_expired(&self) {
        let now = Instant::now();
        self.source_rates.lock().await.prune(now);
        let ExpirationOutcome {
            room_teardowns,
            bootstrap_timeouts,
            attachment_timeouts,
        } = self.core.lock().await.expire(
            now,
            self.config.limits.room_idle_timeout(),
            self.config.limits.host_reconnect_grace(),
            self.config.limits.bootstrap_timeout(),
            self.config.limits.attachment_idle_timeout(),
        );
        for teardown in room_teardowns {
            self.dispatch_teardown(teardown).await;
        }
        for timed_out in bootstrap_timeouts {
            self.close_bootstrap_timeout(timed_out).await;
        }
        for timed_out in attachment_timeouts {
            self.dispatch_attachment_abort(timed_out).await;
        }
    }

    async fn close_bootstrap_timeout(&self, timed_out: BootstrapTimeoutOutcome) {
        self.record_bootstrap_failure(
            timed_out.left.sid,
            timed_out.left.client_id,
            ProtocolErrorCode::BootstrapTimeout,
        );
        self.metrics
            .protocol_error(ProtocolErrorCode::BootstrapTimeout);
        {
            let removed_peer = self.peers.lock().await.remove(&timed_out.connection_id);
            if let Some(peer) = removed_peer {
                let _queued =
                    peer.control
                        .try_send(ControlOutbound::Close(ControlFrameV1::Error {
                            code: ProtocolErrorCode::BootstrapTimeout,
                        }));
            }
        }
        self.observe_joiner_left(&timed_out.left);
        self.dispatch(joiner_left_deliveries(timed_out.left)).await;
    }

    async fn run_reaper(self: Arc<Self>) {
        let mut interval = time::interval(REAPER_INTERVAL);
        interval.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut shutdown = self.subscribe_shutdown();
        loop {
            tokio::select! {
                biased;
                changed = shutdown.changed() => {
                    if changed.is_err() || *shutdown.borrow() {
                        return;
                    }
                }
                _ = interval.tick() => self.reap_expired().await,
            }
        }
    }

    async fn dispatch<I>(&self, deliveries: I)
    where
        I: IntoIterator<Item = Delivery>,
    {
        let mut pending: VecDeque<_> = deliveries.into_iter().collect();
        while let Some(delivery) = pending.pop_front() {
            let connection_id = delivery.connection_id;
            if let Some(code) = outbound_error(&delivery.outbound) {
                self.metrics.protocol_error(code);
            }
            let queued = {
                let peers = self.peers.lock().await;
                peers
                    .get(&connection_id)
                    .is_some_and(|peer| peer.control.try_send(delivery.outbound).is_ok())
            };
            if queued {
                continue;
            }

            self.record_backpressure(connection_id, BackpressureAction::Disconnect)
                .await;
            let removed = self.peers.lock().await.remove(&connection_id).is_some();
            if !removed {
                continue;
            }
            let outcome = self.core.lock().await.disconnect_with_host_reason(
                connection_id,
                Instant::now(),
                RoomCloseReason::RelayBackpressure,
            );
            self.observe_disconnect(&outcome);
            pending.extend(disconnect_deliveries(outcome));
        }
    }
}

const fn binding_role(binding: Option<ConnectionBinding>) -> ConnectionRole {
    match binding {
        Some(ConnectionBinding::Host { .. }) => ConnectionRole::Host,
        Some(ConnectionBinding::Joiner { .. }) => ConnectionRole::Joiner,
        Some(ConnectionBinding::Unauthenticated) => ConnectionRole::Unauthenticated,
        None => ConnectionRole::Unknown,
    }
}

fn duration_millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

const fn bootstrap_failure(
    code: ProtocolErrorCode,
) -> Option<(BootstrapResult, BootstrapFailureReason)> {
    match code {
        ProtocolErrorCode::BootstrapTimeout => {
            Some((BootstrapResult::Timeout, BootstrapFailureReason::Timeout))
        }
        ProtocolErrorCode::BootstrapTooLarge => {
            Some((BootstrapResult::TooLarge, BootstrapFailureReason::TooLarge))
        }
        ProtocolErrorCode::BootstrapOverflow => Some((
            BootstrapResult::BufferOverflow,
            BootstrapFailureReason::BufferOverflow,
        )),
        ProtocolErrorCode::SnapshotIncompatible => Some((
            BootstrapResult::Incompatible,
            BootstrapFailureReason::Incompatible,
        )),
        ProtocolErrorCode::SnapshotInvalid => {
            Some((BootstrapResult::Invalid, BootstrapFailureReason::Invalid))
        }
        _ => None,
    }
}

const fn is_protocol_violation(code: ProtocolErrorCode) -> bool {
    matches!(
        code,
        ProtocolErrorCode::ProtocolMismatch
            | ProtocolErrorCode::InvalidRole
            | ProtocolErrorCode::InvalidMessage
            | ProtocolErrorCode::InvalidSequence
            | ProtocolErrorCode::SnapshotIncompatible
            | ProtocolErrorCode::SnapshotInvalid
            | ProtocolErrorCode::FrameTooLarge
    )
}

const fn outbound_error(outbound: &ControlOutbound) -> Option<ProtocolErrorCode> {
    match outbound {
        ControlOutbound::Control(ControlFrameV1::Error { code })
        | ControlOutbound::Close(ControlFrameV1::Error { code }) => Some(*code),
        ControlOutbound::Control(_) | ControlOutbound::Close(_) => None,
    }
}

fn is_failed_join(code: ProtocolErrorCode) -> bool {
    matches!(
        code,
        ProtocolErrorCode::UnknownRoom
            | ProtocolErrorCode::RoomClosed
            | ProtocolErrorCode::TokenRevoked
            | ProtocolErrorCode::InviteInvalid
    )
}

fn sealed_error_code(error: &EnvelopeError) -> ProtocolErrorCode {
    match error {
        EnvelopeError::FrameTooLarge => ProtocolErrorCode::FrameTooLarge,
        EnvelopeError::Version(_) => ProtocolErrorCode::ProtocolMismatch,
        EnvelopeError::InvalidSequence => ProtocolErrorCode::InvalidSequence,
        EnvelopeError::WrongRoom => ProtocolErrorCode::UnknownRoom,
        EnvelopeError::WrongSender | EnvelopeError::InvalidSenderRoute => {
            ProtocolErrorCode::InvalidRole
        }
        EnvelopeError::PayloadMetadata(ValidationError::AttachmentTooLarge) => {
            ProtocolErrorCode::AttachmentTooLarge
        }
        EnvelopeError::PayloadMetadata(ValidationError::InvalidAttachment) => {
            ProtocolErrorCode::AttachmentProtocolError
        }
        EnvelopeError::InvalidPrefix
        | EnvelopeError::InvalidPostcard(_)
        | EnvelopeError::TrailingData
        | EnvelopeError::WrongRecipient
        | EnvelopeError::InvalidEnvelope
        | EnvelopeError::InvalidPayload(_)
        | EnvelopeError::PayloadMetadata(_)
        | EnvelopeError::Crypto(_) => ProtocolErrorCode::InvalidMessage,
    }
}

fn relay_presence_deliveries(presence: RelayPresence) -> Vec<Delivery> {
    presence
        .member_connections
        .into_iter()
        .map(|connection_id| {
            Delivery::control(
                connection_id,
                ControlFrameV1::PresenceChanged {
                    sid: presence.sid,
                    clients: presence.clients.clone(),
                },
            )
        })
        .collect()
}

fn disconnect_deliveries(outcome: DisconnectOutcome) -> Vec<Delivery> {
    match outcome {
        DisconnectOutcome::None => Vec::new(),
        DisconnectOutcome::JoinerLeft(left) => joiner_left_deliveries(left),
        DisconnectOutcome::HostSuspended(suspended) => host_suspended_deliveries(&suspended),
        DisconnectOutcome::RoomClosed(teardown) => teardown_deliveries(&teardown),
    }
}

fn host_suspended_deliveries(suspended: &HostSuspendedOutcome) -> Vec<Delivery> {
    let closed = ControlFrameV1::Closed {
        sid: suspended.sid,
        reason: RoomCloseReason::HostDisconnected,
    };
    suspended
        .joiner_connections
        .iter()
        .copied()
        .map(|connection_id| Delivery::close(connection_id, closed.clone()))
        .collect()
}

fn host_takeover_deliveries(displaced: &HostSuspendedOutcome) -> Vec<Delivery> {
    let closed = ControlFrameV1::Closed {
        sid: displaced.sid,
        reason: RoomCloseReason::HostDisconnected,
    };
    let mut deliveries = Vec::with_capacity(displaced.joiner_connections.len() + 1);
    deliveries.push(Delivery::close(
        displaced.host_connection_id,
        closed.clone(),
    ));
    deliveries.extend(
        displaced
            .joiner_connections
            .iter()
            .copied()
            .map(|connection_id| Delivery::close(connection_id, closed.clone())),
    );
    deliveries
}

fn joiner_left_deliveries(left: JoinerLeftOutcome) -> Vec<Delivery> {
    let mut deliveries = Vec::with_capacity(left.member_connections.len() + 2);
    if let Some(abort) = left.attachment_abort {
        deliveries.push(Delivery::control(
            left.host_connection_id,
            ControlFrameV1::AttachmentAborted {
                sid: abort.sid,
                client_id: abort.client_id,
                transfer_id: abort.transfer_id,
                reason: abort.reason,
            },
        ));
    }
    deliveries.push(Delivery::control(
        left.host_connection_id,
        ControlFrameV1::ViewerLeft {
            sid: left.sid,
            client_id: left.client_id,
        },
    ));
    for member in left.member_connections {
        deliveries.push(Delivery::control(
            member,
            ControlFrameV1::PresenceChanged {
                sid: left.sid,
                clients: left.presence.clone(),
            },
        ));
    }
    deliveries
}

fn teardown_deliveries(teardown: &RoomTeardown) -> Vec<Delivery> {
    let closed = ControlFrameV1::Closed {
        sid: teardown.sid,
        reason: teardown.reason,
    };
    teardown
        .all_connections()
        .into_iter()
        .map(|connection_id| Delivery::close(connection_id, closed.clone()))
        .collect()
}

async fn healthz(State(runtime): State<Arc<BrokerRuntime>>) -> StatusCode {
    if runtime.is_shutting_down() {
        StatusCode::SERVICE_UNAVAILABLE
    } else {
        StatusCode::NO_CONTENT
    }
}

async fn metrics(State(runtime): State<Arc<BrokerRuntime>>) -> impl IntoResponse {
    let gauges = runtime.metric_gauges().await;
    (
        [(
            header::CONTENT_TYPE,
            "text/plain; version=0.0.4; charset=utf-8",
        )],
        runtime.metrics.render(gauges),
    )
}

async fn traffic(State(runtime): State<Arc<BrokerRuntime>>) -> Response {
    let report = runtime.traffic_report(Instant::now()).await;
    serde_json::to_string(&report).map_or_else(
        |_| StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        |body| {
            (
                [
                    (header::CONTENT_TYPE, "application/json; charset=utf-8"),
                    (header::CACHE_CONTROL, "no-store"),
                ],
                body,
            )
                .into_response()
        },
    )
}

async fn websocket_upgrade(
    ConnectInfo(peer_address): ConnectInfo<SocketAddr>,
    State(runtime): State<Arc<BrokerRuntime>>,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Response {
    if runtime.is_shutting_down() {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    let source = source_key(
        peer_address.ip(),
        &headers,
        runtime.config.server.trust_proxy_headers,
    );
    let Ok(connection_slot) = runtime.connection_slots.clone().try_acquire_owned() else {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    };
    upgrade
        .max_message_size(SEALED_FRAME_MAX_BYTES)
        .max_frame_size(SEALED_FRAME_MAX_BYTES)
        .on_upgrade(move |socket| handle_socket(socket, runtime, source, connection_slot))
        .into_response()
}

async fn handle_socket(
    socket: WebSocket,
    runtime: Arc<BrokerRuntime>,
    source: IpAddr,
    _connection_slot: OwnedSemaphorePermit,
) {
    let connection_id = runtime.allocate_connection_id();
    let (mut writer, reader) = socket.split();
    let write_timeout = runtime.config.limits.websocket_write_timeout();
    match runtime.register(connection_id, source).await {
        Ok(registered) => {
            run_socket_loop(
                writer,
                reader,
                &runtime,
                connection_id,
                source,
                registered,
                write_timeout,
            )
            .await;
        }
        Err(code) => {
            runtime.metrics.protocol_error(code);
            send_error_and_close(&mut writer, code, write_timeout).await;
            return;
        }
    }
    runtime.finish_connection(connection_id).await;
}

async fn run_socket_loop(
    mut writer: SplitSink<WebSocket, Message>,
    mut reader: SplitStream<WebSocket>,
    runtime: &BrokerRuntime,
    connection_id: ConnectionId,
    source: IpAddr,
    registered: RegisteredPeer,
    write_timeout: Duration,
) {
    let RegisteredPeer {
        control: mut control_outbound,
        data: mut data_outbound,
        bulk: mut bulk_outbound,
        shutdown: mut shutdown_signal,
    } = registered;
    let unauthenticated_deadline =
        TokioInstant::now() + runtime.config.limits.unauthenticated_timeout();
    let mut bound = false;
    let mut shutdown_signal_open = true;

    loop {
        let is_bound = bound;
        let timeout = async move {
            if is_bound {
                future::pending::<()>().await;
            } else {
                time::sleep_until(unauthenticated_deadline).await;
            }
        };
        tokio::pin!(timeout);

        tokio::select! {
            biased;
            changed = shutdown_signal.changed(), if shutdown_signal_open => {
                let outbound = shutdown_signal.borrow_and_update().clone();
                if let Some(ShutdownOutbound::Room(frame)) = &outbound {
                    let _sent = send_control(&mut writer, frame, write_timeout).await;
                }
                if outbound.is_some() {
                    let _closed =
                        send_message(&mut writer, Message::Close(None), write_timeout).await;
                    break;
                }
                if changed.is_err() {
                    // Removing a peer drops this sender too. Drain its typed close from the
                    // control queue instead of mistaking ordinary teardown for broker shutdown.
                    shutdown_signal_open = false;
                }
            }
            queued = control_outbound.recv() => {
                if !write_control_outbound(queued, &mut writer, write_timeout).await {
                    break;
                }
            }
            queued = data_outbound.recv() => {
                let Some(queued) = queued else {
                    break;
                };
                if !write_queued_data(
                    queued,
                    runtime,
                    connection_id,
                    &mut writer,
                    write_timeout,
                ).await {
                    break;
                }
            }
            queued = bulk_outbound.recv() => {
                let Some(queued) = queued else {
                    break;
                };
                if !write_queued_data(
                    queued,
                    runtime,
                    connection_id,
                    &mut writer,
                    write_timeout,
                ).await {
                    break;
                }
            }
            incoming = reader.next() => {
                match handle_incoming(
                    incoming,
                    runtime,
                    connection_id,
                    source,
                    &mut writer,
                    write_timeout,
                ).await {
                    IncomingOutcome::Continue => {}
                    IncomingOutcome::Bound => bound = true,
                    IncomingOutcome::Break => break,
                }
            }
            () = &mut timeout => {
                runtime
                    .metrics
                    .protocol_error(ProtocolErrorCode::AuthenticationFailed);
                send_error_and_close(
                    &mut writer,
                    ProtocolErrorCode::AuthenticationFailed,
                    write_timeout,
                ).await;
                break;
            }
        }
    }
}

async fn write_control_outbound(
    outbound: Option<ControlOutbound>,
    writer: &mut SplitSink<WebSocket, Message>,
    write_timeout: Duration,
) -> bool {
    match outbound {
        Some(ControlOutbound::Control(frame)) => send_control(writer, &frame, write_timeout).await,
        Some(ControlOutbound::Close(frame)) => {
            let _sent = send_control(writer, &frame, write_timeout).await;
            let _closed = send_message(writer, Message::Close(None), write_timeout).await;
            false
        }
        None => false,
    }
}

async fn write_queued_data(
    queued: QueuedData,
    runtime: &BrokerRuntime,
    connection_id: ConnectionId,
    writer: &mut SplitSink<WebSocket, Message>,
    write_timeout: Duration,
) -> bool {
    let keep_open = match queued.item {
        DataItem::Binary(frame) => {
            send_message(
                writer,
                Message::Binary(Bytes::clone(frame.bytes())),
                write_timeout,
            )
            .await
        }
        DataItem::Activate { sid, client_id } => {
            runtime.activate_joiner(connection_id, sid, client_id).await
        }
    };
    drop(queued.frame_permit);
    drop(queued.byte_permit);
    keep_open
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum IncomingOutcome {
    Continue,
    Bound,
    Break,
}

async fn handle_incoming(
    incoming: Option<Result<Message, axum::Error>>,
    runtime: &BrokerRuntime,
    connection_id: ConnectionId,
    source: IpAddr,
    writer: &mut SplitSink<WebSocket, Message>,
    write_timeout: Duration,
) -> IncomingOutcome {
    let Some(message) = incoming else {
        return IncomingOutcome::Break;
    };
    let Ok(message) = message else {
        return IncomingOutcome::Break;
    };
    match message {
        Message::Text(text) => {
            let Ok(frame) = control::decode(text.as_bytes()) else {
                runtime
                    .record_fatal_disconnect(connection_id, ProtocolErrorCode::InvalidMessage)
                    .await;
                send_error_and_close(writer, ProtocolErrorCode::InvalidMessage, write_timeout)
                    .await;
                return IncomingOutcome::Break;
            };
            match runtime.handle_control(connection_id, source, frame).await {
                HandleOutcome::Continue => IncomingOutcome::Continue,
                HandleOutcome::Bound => IncomingOutcome::Bound,
                HandleOutcome::Terminate(code) => {
                    runtime.record_fatal_disconnect(connection_id, code).await;
                    send_error_and_close(writer, code, write_timeout).await;
                    IncomingOutcome::Break
                }
            }
        }
        Message::Binary(frame) => match runtime.handle_binary(connection_id, frame).await {
            HandleOutcome::Continue => IncomingOutcome::Continue,
            HandleOutcome::Bound => IncomingOutcome::Bound,
            HandleOutcome::Terminate(code) => {
                runtime.record_fatal_disconnect(connection_id, code).await;
                send_error_and_close(writer, code, write_timeout).await;
                IncomingOutcome::Break
            }
        },
        Message::Ping(payload) => {
            runtime
                .core
                .lock()
                .await
                .touch_connection(connection_id, Instant::now());
            if send_message(writer, Message::Pong(payload), write_timeout).await {
                IncomingOutcome::Continue
            } else {
                IncomingOutcome::Break
            }
        }
        Message::Pong(_) => {
            runtime
                .core
                .lock()
                .await
                .touch_connection(connection_id, Instant::now());
            IncomingOutcome::Continue
        }
        Message::Close(frame) => {
            let _closed = send_message(writer, Message::Close(frame), write_timeout).await;
            IncomingOutcome::Break
        }
    }
}

async fn send_message(
    writer: &mut SplitSink<WebSocket, Message>,
    message: Message,
    write_timeout: Duration,
) -> bool {
    matches!(
        time::timeout(write_timeout, writer.send(message)).await,
        Ok(Ok(()))
    )
}

async fn send_control(
    writer: &mut SplitSink<WebSocket, Message>,
    frame: &ControlFrameV1,
    write_timeout: Duration,
) -> bool {
    let Ok(encoded) = control::encode(frame) else {
        return false;
    };
    send_message(writer, Message::Text(encoded.into()), write_timeout).await
}

async fn send_error_and_close(
    writer: &mut SplitSink<WebSocket, Message>,
    code: ProtocolErrorCode,
    write_timeout: Duration,
) {
    let _sent = send_control(writer, &ControlFrameV1::Error { code }, write_timeout).await;
    let _closed = send_message(writer, Message::Close(None), write_timeout).await;
}

fn app(runtime: Arc<BrokerRuntime>) -> Router {
    let projects = crate::project_relay::router(
        runtime.subscribe_shutdown(),
        Arc::clone(&runtime.connection_slots),
        Arc::clone(&runtime.relay_memory),
        runtime.config.server.trust_proxy_headers,
    );
    Router::new()
        .route("/healthz", get(healthz))
        .route("/ws", get(websocket_upgrade))
        .with_state(runtime)
        .merge(projects)
}

fn metrics_app(runtime: Arc<BrokerRuntime>) -> Router {
    Router::new()
        .route("/metrics", get(metrics))
        .route("/traffic", get(traffic))
        .with_state(runtime)
}

async fn wait_for_shutdown(mut shutdown: watch::Receiver<bool>) {
    if *shutdown.borrow() {
        return;
    }
    while shutdown.changed().await.is_ok() {
        if *shutdown.borrow() {
            return;
        }
    }
}

/// Run the configured broker on an already-bound listener.
///
/// # Errors
///
/// Returns invalid configuration, listener, or HTTP serving failures.
pub async fn serve(listener: TcpListener, config: BrokerConfig) -> io::Result<()> {
    serve_with_shutdown(listener, config, future::pending()).await
}

/// Run the broker until the supplied shutdown future resolves.
///
/// # Errors
///
/// Returns invalid configuration, listener, or HTTP serving failures.
pub async fn serve_with_shutdown<S>(
    listener: TcpListener,
    config: BrokerConfig,
    shutdown: S,
) -> io::Result<()>
where
    S: Future<Output = ()> + Send,
{
    config
        .validate()
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
    let metrics_listener = match config.server.metrics_listen {
        Some(address) => Some(TcpListener::bind(address).await?),
        None => None,
    };
    let runtime = Arc::new(BrokerRuntime::new(config));
    runtime.restore_rooms().await;
    let router = app(Arc::clone(&runtime));
    let metrics_router = metrics_app(Arc::clone(&runtime));
    let reaper = Arc::clone(&runtime).run_reaper();
    let websocket_shutdown = runtime.subscribe_shutdown();
    let metrics_shutdown = runtime.subscribe_shutdown();
    // Relay frames are small and interactive. With Nagle on, each one can wait
    // for the ACK of the previous frame on the same connection.
    let listener = listener.tap_io(|stream| {
        let _ = stream.set_nodelay(true);
    });
    let websocket_server = axum::serve(
        listener,
        router.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(wait_for_shutdown(websocket_shutdown))
    .into_future();
    let metrics_server = async move {
        if let Some(metrics_listener) = metrics_listener {
            axum::serve(metrics_listener, metrics_router)
                .with_graceful_shutdown(wait_for_shutdown(metrics_shutdown))
                .await
        } else {
            wait_for_shutdown(metrics_shutdown).await;
            Ok(())
        }
    };
    tokio::pin!(websocket_server);
    tokio::pin!(reaper);
    tokio::pin!(metrics_server);
    tokio::pin!(shutdown);
    tokio::select! {
        result = &mut websocket_server => result,
        result = &mut metrics_server => result,
        () = &mut reaper => Ok(()),
        () = &mut shutdown => {
            runtime.begin_shutdown().await;
            drop(runtime);
            let (websocket_result, metrics_result, ()) =
                tokio::join!(&mut websocket_server, &mut metrics_server, &mut reaper);
            websocket_result?;
            metrics_result
        }
    }
}
