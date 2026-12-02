use std::sync::atomic::{AtomicU64, Ordering};

use muxdock_share_proto::error::{AttachmentAbortReason, ProtocolErrorCode, RoomCloseReason};
use serde::Serialize;

const PROTOCOL_ERROR_COUNT: usize = 25;
const ROOM_CLOSE_REASON_COUNT: usize = 7;
const ATTACHMENT_ABORT_REASON_COUNT: usize = 17;
const BOOTSTRAP_RESULT_COUNT: usize = 6;
const RATE_LIMIT_SCOPE_COUNT: usize = 4;
const BACKPRESSURE_ACTION_COUNT: usize = 4;
const CONNECTION_ROLE_COUNT: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RelayDirection {
    HostToJoiner,
    JoinerToHost,
}

impl RelayDirection {
    const ALL: [Self; 2] = [Self::HostToJoiner, Self::JoinerToHost];

    const fn index(self) -> usize {
        match self {
            Self::HostToJoiner => 0,
            Self::JoinerToHost => 1,
        }
    }

    const fn label(self) -> &'static str {
        match self {
            Self::HostToJoiner => "host_to_joiner",
            Self::JoinerToHost => "joiner_to_host",
        }
    }
}

/// Successfully queued sealed relay frames and bytes for one direction.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct DirectionTrafficSnapshot {
    pub frames: u64,
    pub bytes: u64,
}

/// Successfully queued sealed relay traffic split by broker direction.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct RelayTrafficSnapshot {
    pub host_to_joiner: DirectionTrafficSnapshot,
    pub joiner_to_host: DirectionTrafficSnapshot,
}

/// Per-room relay counters shared with deliveries until queue admission is known.
#[derive(Debug, Default)]
pub struct RoomTraffic {
    frames: [AtomicU64; 2],
    bytes: [AtomicU64; 2],
}

impl RoomTraffic {
    pub fn relayed(&self, direction: RelayDirection, bytes: usize) {
        increment(&self.frames[direction.index()]);
        self.bytes[direction.index()].fetch_add(bytes_u64(bytes), Ordering::Relaxed);
    }

    #[must_use]
    pub fn snapshot(&self) -> RelayTrafficSnapshot {
        traffic_snapshot(&self.frames, &self.bytes)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BootstrapResult {
    Success,
    Timeout,
    TooLarge,
    BufferOverflow,
    Incompatible,
    Invalid,
}

impl BootstrapResult {
    const ALL: [Self; BOOTSTRAP_RESULT_COUNT] = [
        Self::Success,
        Self::Timeout,
        Self::TooLarge,
        Self::BufferOverflow,
        Self::Incompatible,
        Self::Invalid,
    ];

    const fn index(self) -> usize {
        match self {
            Self::Success => 0,
            Self::Timeout => 1,
            Self::TooLarge => 2,
            Self::BufferOverflow => 3,
            Self::Incompatible => 4,
            Self::Invalid => 5,
        }
    }

    const fn label(self) -> &'static str {
        match self {
            Self::Success => "success",
            Self::Timeout => "timeout",
            Self::TooLarge => "too_large",
            Self::BufferOverflow => "buffer_overflow",
            Self::Incompatible => "incompatible",
            Self::Invalid => "invalid",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RateLimitScope {
    HostOpen,
    Join,
    /// One source already holds its share of sockets (ADR-0253).
    SourceConnections,
    /// One source already has its share of rooms (ADR-0253).
    SourceRooms,
}

impl RateLimitScope {
    const ALL: [Self; RATE_LIMIT_SCOPE_COUNT] = [
        Self::HostOpen,
        Self::Join,
        Self::SourceConnections,
        Self::SourceRooms,
    ];

    const fn index(self) -> usize {
        match self {
            Self::HostOpen => 0,
            Self::Join => 1,
            Self::SourceConnections => 2,
            Self::SourceRooms => 3,
        }
    }

    const fn label(self) -> &'static str {
        match self {
            Self::HostOpen => "host_open",
            Self::Join => "join",
            Self::SourceConnections => "source_connections",
            Self::SourceRooms => "source_rooms",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BackpressureAction {
    Disconnect,
    RejectSource,
    CloseRoom,
    AbortAttachment,
}

impl BackpressureAction {
    const ALL: [Self; BACKPRESSURE_ACTION_COUNT] = [
        Self::Disconnect,
        Self::RejectSource,
        Self::CloseRoom,
        Self::AbortAttachment,
    ];

    const fn index(self) -> usize {
        match self {
            Self::Disconnect => 0,
            Self::RejectSource => 1,
            Self::CloseRoom => 2,
            Self::AbortAttachment => 3,
        }
    }

    const fn label(self) -> &'static str {
        match self {
            Self::Disconnect => "disconnect",
            Self::RejectSource => "reject_source",
            Self::CloseRoom => "close_room",
            Self::AbortAttachment => "abort_attachment",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionRole {
    Host,
    Joiner,
    Unauthenticated,
    Unknown,
}

impl ConnectionRole {
    const ALL: [Self; CONNECTION_ROLE_COUNT] = [
        Self::Host,
        Self::Joiner,
        Self::Unauthenticated,
        Self::Unknown,
    ];

    const fn index(self) -> usize {
        match self {
            Self::Host => 0,
            Self::Joiner => 1,
            Self::Unauthenticated => 2,
            Self::Unknown => 3,
        }
    }

    const fn label(self) -> &'static str {
        match self {
            Self::Host => "host",
            Self::Joiner => "joiner",
            Self::Unauthenticated => "unauthenticated",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BrokerGauges {
    pub ws_connections_open: usize,
    pub rooms_open: usize,
    pub joiners_connected: usize,
    pub attachment_inflight: usize,
    pub buffered_relay_bytes: usize,
}

pub struct BrokerMetrics {
    host_open: AtomicU64,
    host_resume: AtomicU64,
    join_attempt: AtomicU64,
    join_success: AtomicU64,
    invite_rotate: AtomicU64,
    attachment_offer: AtomicU64,
    attachment_result_unknown: AtomicU64,
    join_reject: [AtomicU64; PROTOCOL_ERROR_COUNT],
    bootstrap: [AtomicU64; BOOTSTRAP_RESULT_COUNT],
    room_close: [AtomicU64; ROOM_CLOSE_REASON_COUNT],
    frames_relayed: [AtomicU64; 2],
    bytes_relayed: [AtomicU64; 2],
    attachment_abort: [AtomicU64; ATTACHMENT_ABORT_REASON_COUNT],
    rate_limit_hit: [AtomicU64; RATE_LIMIT_SCOPE_COUNT],
    protocol_error: [AtomicU64; PROTOCOL_ERROR_COUNT],
    backpressure_action: [[AtomicU64; CONNECTION_ROLE_COUNT]; BACKPRESSURE_ACTION_COUNT],
}

impl Default for BrokerMetrics {
    fn default() -> Self {
        Self {
            host_open: AtomicU64::new(0),
            host_resume: AtomicU64::new(0),
            join_attempt: AtomicU64::new(0),
            join_success: AtomicU64::new(0),
            invite_rotate: AtomicU64::new(0),
            attachment_offer: AtomicU64::new(0),
            attachment_result_unknown: AtomicU64::new(0),
            join_reject: std::array::from_fn(|_| AtomicU64::new(0)),
            bootstrap: std::array::from_fn(|_| AtomicU64::new(0)),
            room_close: std::array::from_fn(|_| AtomicU64::new(0)),
            frames_relayed: std::array::from_fn(|_| AtomicU64::new(0)),
            bytes_relayed: std::array::from_fn(|_| AtomicU64::new(0)),
            attachment_abort: std::array::from_fn(|_| AtomicU64::new(0)),
            rate_limit_hit: std::array::from_fn(|_| AtomicU64::new(0)),
            protocol_error: std::array::from_fn(|_| AtomicU64::new(0)),
            backpressure_action: std::array::from_fn(|_| {
                std::array::from_fn(|_| AtomicU64::new(0))
            }),
        }
    }
}

impl BrokerMetrics {
    pub fn host_opened(&self) {
        increment(&self.host_open);
    }

    pub fn host_resumed(&self) {
        increment(&self.host_resume);
    }

    pub fn join_attempted(&self) {
        increment(&self.join_attempt);
    }

    pub fn join_succeeded(&self) {
        increment(&self.join_success);
    }

    pub fn join_rejected(&self, code: ProtocolErrorCode) {
        increment(&self.join_reject[protocol_error_index(code)]);
    }

    pub fn bootstrap(&self, result: BootstrapResult) {
        increment(&self.bootstrap[result.index()]);
    }

    pub fn room_closed(&self, reason: RoomCloseReason) {
        increment(&self.room_close[room_close_reason_index(reason)]);
    }

    pub fn invite_rotated(&self) {
        increment(&self.invite_rotate);
    }

    pub fn relayed(&self, direction: RelayDirection, bytes: usize) {
        increment(&self.frames_relayed[direction.index()]);
        self.bytes_relayed[direction.index()].fetch_add(bytes_u64(bytes), Ordering::Relaxed);
    }

    #[must_use]
    pub fn relay_traffic(&self) -> RelayTrafficSnapshot {
        traffic_snapshot(&self.frames_relayed, &self.bytes_relayed)
    }

    pub fn attachment_offered(&self) {
        increment(&self.attachment_offer);
    }

    pub fn attachment_aborted(&self, reason: AttachmentAbortReason) {
        increment(&self.attachment_abort[attachment_abort_reason_index(reason)]);
    }

    pub fn attachment_result_unknown(&self) {
        increment(&self.attachment_result_unknown);
    }

    pub fn rate_limited(&self, scope: RateLimitScope) {
        increment(&self.rate_limit_hit[scope.index()]);
    }

    pub fn protocol_error(&self, code: ProtocolErrorCode) {
        increment(&self.protocol_error[protocol_error_index(code)]);
    }

    pub fn backpressure(&self, action: BackpressureAction, role: ConnectionRole) {
        increment(&self.backpressure_action[action.index()][role.index()]);
    }

    pub fn render(&self, gauges: BrokerGauges) -> String {
        let mut output = String::with_capacity(16 * 1024);
        Self::render_gauges(&mut output, gauges);
        self.render_admission(&mut output);
        self.render_relay(&mut output);
        self.render_attachments(&mut output);
        self.render_guardrails(&mut output);
        output
    }

    fn render_gauges(output: &mut String, gauges: BrokerGauges) {
        push_gauge(
            output,
            "broker_ws_connections_open",
            gauges.ws_connections_open,
        );
        push_gauge(output, "broker_rooms_open", gauges.rooms_open);
        push_gauge(output, "broker_joiners_connected", gauges.joiners_connected);
        push_gauge(
            output,
            "broker_attachment_inflight",
            gauges.attachment_inflight,
        );
        push_gauge(
            output,
            "broker_buffered_relay_bytes",
            gauges.buffered_relay_bytes,
        );
    }

    fn render_admission(&self, output: &mut String) {
        push_counter(output, "broker_host_open_total", load(&self.host_open));
        push_counter(output, "broker_host_resume_total", load(&self.host_resume));
        push_counter(
            output,
            "broker_join_attempt_total",
            load(&self.join_attempt),
        );
        push_counter(
            output,
            "broker_join_success_total",
            load(&self.join_success),
        );
        for code in PROTOCOL_ERRORS {
            push_labeled_counter(
                output,
                "broker_join_reject_total",
                "code",
                protocol_error_label(code),
                load(&self.join_reject[protocol_error_index(code)]),
            );
        }
        for result in BootstrapResult::ALL {
            push_labeled_counter(
                output,
                "broker_bootstrap_total",
                "result",
                result.label(),
                load(&self.bootstrap[result.index()]),
            );
        }
        for reason in ROOM_CLOSE_REASONS {
            push_labeled_counter(
                output,
                "broker_room_close_total",
                "reason",
                room_close_reason_label(reason),
                load(&self.room_close[room_close_reason_index(reason)]),
            );
        }
        push_counter(
            output,
            "broker_invite_rotate_total",
            load(&self.invite_rotate),
        );
    }

    fn render_relay(&self, output: &mut String) {
        for direction in RelayDirection::ALL {
            push_labeled_counter(
                output,
                "broker_frames_relayed_total",
                "direction",
                direction.label(),
                load(&self.frames_relayed[direction.index()]),
            );
            push_labeled_counter(
                output,
                "broker_bytes_relayed_total",
                "direction",
                direction.label(),
                load(&self.bytes_relayed[direction.index()]),
            );
        }
    }

    fn render_attachments(&self, output: &mut String) {
        push_counter(
            output,
            "broker_attachment_offer_total",
            load(&self.attachment_offer),
        );
        for reason in ATTACHMENT_ABORT_REASONS {
            push_labeled_counter(
                output,
                "broker_attachment_abort_total",
                "reason",
                attachment_abort_reason_label(reason),
                load(&self.attachment_abort[attachment_abort_reason_index(reason)]),
            );
        }
        for (label, value) in [
            ("true", 0),
            ("false", 0),
            ("unknown", load(&self.attachment_result_unknown)),
        ] {
            push_labeled_counter(output, "broker_attachment_result_total", "ok", label, value);
        }
    }

    fn render_guardrails(&self, output: &mut String) {
        for scope in RateLimitScope::ALL {
            push_labeled_counter(
                output,
                "broker_rate_limit_hit_total",
                "scope",
                scope.label(),
                load(&self.rate_limit_hit[scope.index()]),
            );
        }
        for code in PROTOCOL_ERRORS {
            push_labeled_counter(
                output,
                "broker_protocol_error_total",
                "code",
                protocol_error_label(code),
                load(&self.protocol_error[protocol_error_index(code)]),
            );
        }
        for action in BackpressureAction::ALL {
            for role in ConnectionRole::ALL {
                output.push_str("broker_backpressure_action_total{action=\"");
                output.push_str(action.label());
                output.push_str("\",conn_role=\"");
                output.push_str(role.label());
                output.push_str("\"} ");
                output.push_str(
                    &load(&self.backpressure_action[action.index()][role.index()]).to_string(),
                );
                output.push('\n');
            }
        }
    }
}

fn increment(counter: &AtomicU64) {
    counter.fetch_add(1, Ordering::Relaxed);
}

fn load(counter: &AtomicU64) -> u64 {
    counter.load(Ordering::Relaxed)
}

fn bytes_u64(bytes: usize) -> u64 {
    u64::try_from(bytes).unwrap_or(u64::MAX)
}

fn traffic_snapshot(frames: &[AtomicU64; 2], bytes: &[AtomicU64; 2]) -> RelayTrafficSnapshot {
    let direction = |direction: RelayDirection| DirectionTrafficSnapshot {
        frames: load(&frames[direction.index()]),
        bytes: load(&bytes[direction.index()]),
    };
    RelayTrafficSnapshot {
        host_to_joiner: direction(RelayDirection::HostToJoiner),
        joiner_to_host: direction(RelayDirection::JoinerToHost),
    }
}

fn push_gauge(output: &mut String, name: &str, value: usize) {
    output.push_str("# TYPE ");
    output.push_str(name);
    output.push_str(" gauge\n");
    output.push_str(name);
    output.push(' ');
    output.push_str(&value.to_string());
    output.push('\n');
}

fn push_counter(output: &mut String, name: &str, value: u64) {
    output.push_str("# TYPE ");
    output.push_str(name);
    output.push_str(" counter\n");
    output.push_str(name);
    output.push(' ');
    output.push_str(&value.to_string());
    output.push('\n');
}

fn push_labeled_counter(
    output: &mut String,
    name: &str,
    label_name: &str,
    label_value: &str,
    value: u64,
) {
    output.push_str(name);
    output.push('{');
    output.push_str(label_name);
    output.push_str("=\"");
    output.push_str(label_value);
    output.push_str("\"} ");
    output.push_str(&value.to_string());
    output.push('\n');
}

const PROTOCOL_ERRORS: [ProtocolErrorCode; PROTOCOL_ERROR_COUNT] = [
    ProtocolErrorCode::ProtocolMismatch,
    ProtocolErrorCode::InvalidRole,
    ProtocolErrorCode::InvalidMessage,
    ProtocolErrorCode::InvalidSequence,
    ProtocolErrorCode::AuthenticationFailed,
    ProtocolErrorCode::UnknownRoom,
    ProtocolErrorCode::RoomClosed,
    ProtocolErrorCode::HostUnavailable,
    ProtocolErrorCode::TokenRevoked,
    ProtocolErrorCode::InviteInvalid,
    ProtocolErrorCode::InputDisabled,
    ProtocolErrorCode::AttachmentInFlight,
    ProtocolErrorCode::AttachmentTooLarge,
    ProtocolErrorCode::AttachmentProtocolError,
    ProtocolErrorCode::AttachmentWindowExceeded,
    ProtocolErrorCode::BootstrapTimeout,
    ProtocolErrorCode::BootstrapTooLarge,
    ProtocolErrorCode::BootstrapOverflow,
    ProtocolErrorCode::SnapshotIncompatible,
    ProtocolErrorCode::SnapshotInvalid,
    ProtocolErrorCode::RateLimited,
    ProtocolErrorCode::FrameTooLarge,
    ProtocolErrorCode::SlowConsumer,
    ProtocolErrorCode::HostCongested,
    ProtocolErrorCode::InternalError,
];

const ROOM_CLOSE_REASONS: [RoomCloseReason; ROOM_CLOSE_REASON_COUNT] = [
    RoomCloseReason::HostStopped,
    RoomCloseReason::HostDisconnected,
    RoomCloseReason::HostReconnectTimeout,
    RoomCloseReason::BrokerShutdown,
    RoomCloseReason::IdleTimeout,
    RoomCloseReason::RelayBackpressure,
    RoomCloseReason::ProtocolError,
];

const ATTACHMENT_ABORT_REASONS: [AttachmentAbortReason; ATTACHMENT_ABORT_REASON_COUNT] = [
    AttachmentAbortReason::Rejected,
    AttachmentAbortReason::TooLarge,
    AttachmentAbortReason::InvalidMetadata,
    AttachmentAbortReason::InvalidChunk,
    AttachmentAbortReason::WindowExceeded,
    AttachmentAbortReason::IntegrityMismatch,
    AttachmentAbortReason::Timeout,
    AttachmentAbortReason::HostUnavailable,
    AttachmentAbortReason::StagingFailed,
    AttachmentAbortReason::IngestFailed,
    AttachmentAbortReason::UnsupportedTarget,
    AttachmentAbortReason::NotFound,
    AttachmentAbortReason::NotRegularFile,
    AttachmentAbortReason::UnsafeType,
    AttachmentAbortReason::ReadFailed,
    AttachmentAbortReason::ReceiverUnavailable,
    AttachmentAbortReason::OpenFailed,
];

const fn protocol_error_index(code: ProtocolErrorCode) -> usize {
    match code {
        ProtocolErrorCode::ProtocolMismatch => 0,
        ProtocolErrorCode::InvalidRole => 1,
        ProtocolErrorCode::InvalidMessage => 2,
        ProtocolErrorCode::InvalidSequence => 3,
        ProtocolErrorCode::AuthenticationFailed => 4,
        ProtocolErrorCode::UnknownRoom => 5,
        ProtocolErrorCode::RoomClosed => 6,
        ProtocolErrorCode::HostUnavailable => 7,
        ProtocolErrorCode::TokenRevoked => 8,
        ProtocolErrorCode::InviteInvalid => 9,
        ProtocolErrorCode::InputDisabled => 10,
        ProtocolErrorCode::AttachmentInFlight => 11,
        ProtocolErrorCode::AttachmentTooLarge => 12,
        ProtocolErrorCode::AttachmentProtocolError => 13,
        ProtocolErrorCode::AttachmentWindowExceeded => 14,
        ProtocolErrorCode::BootstrapTimeout => 15,
        ProtocolErrorCode::BootstrapTooLarge => 16,
        ProtocolErrorCode::BootstrapOverflow => 17,
        ProtocolErrorCode::SnapshotIncompatible => 18,
        ProtocolErrorCode::SnapshotInvalid => 19,
        ProtocolErrorCode::RateLimited => 20,
        ProtocolErrorCode::FrameTooLarge => 21,
        ProtocolErrorCode::SlowConsumer => 22,
        ProtocolErrorCode::HostCongested => 23,
        ProtocolErrorCode::InternalError => 24,
    }
}

const fn protocol_error_label(code: ProtocolErrorCode) -> &'static str {
    match code {
        ProtocolErrorCode::ProtocolMismatch => "protocol_mismatch",
        ProtocolErrorCode::InvalidRole => "invalid_role",
        ProtocolErrorCode::InvalidMessage => "invalid_message",
        ProtocolErrorCode::InvalidSequence => "invalid_sequence",
        ProtocolErrorCode::AuthenticationFailed => "authentication_failed",
        ProtocolErrorCode::UnknownRoom => "unknown_room",
        ProtocolErrorCode::RoomClosed => "room_closed",
        ProtocolErrorCode::HostUnavailable => "host_unavailable",
        ProtocolErrorCode::TokenRevoked => "token_revoked",
        ProtocolErrorCode::InviteInvalid => "invite_invalid",
        ProtocolErrorCode::InputDisabled => "input_disabled",
        ProtocolErrorCode::AttachmentInFlight => "attachment_in_flight",
        ProtocolErrorCode::AttachmentTooLarge => "attachment_too_large",
        ProtocolErrorCode::AttachmentProtocolError => "attachment_protocol_error",
        ProtocolErrorCode::AttachmentWindowExceeded => "attachment_window_exceeded",
        ProtocolErrorCode::BootstrapTimeout => "bootstrap_timeout",
        ProtocolErrorCode::BootstrapTooLarge => "bootstrap_too_large",
        ProtocolErrorCode::BootstrapOverflow => "bootstrap_overflow",
        ProtocolErrorCode::SnapshotIncompatible => "snapshot_incompatible",
        ProtocolErrorCode::SnapshotInvalid => "snapshot_invalid",
        ProtocolErrorCode::RateLimited => "rate_limited",
        ProtocolErrorCode::FrameTooLarge => "frame_too_large",
        ProtocolErrorCode::SlowConsumer => "slow_consumer",
        ProtocolErrorCode::HostCongested => "host_congested",
        ProtocolErrorCode::InternalError => "internal_error",
    }
}

const fn room_close_reason_index(reason: RoomCloseReason) -> usize {
    match reason {
        RoomCloseReason::HostStopped => 0,
        RoomCloseReason::HostDisconnected => 1,
        RoomCloseReason::HostReconnectTimeout => 2,
        RoomCloseReason::BrokerShutdown => 3,
        RoomCloseReason::IdleTimeout => 4,
        RoomCloseReason::RelayBackpressure => 5,
        RoomCloseReason::ProtocolError => 6,
    }
}

const fn room_close_reason_label(reason: RoomCloseReason) -> &'static str {
    match reason {
        RoomCloseReason::HostStopped => "host_stopped",
        RoomCloseReason::HostDisconnected => "host_disconnected",
        RoomCloseReason::HostReconnectTimeout => "host_reconnect_timeout",
        RoomCloseReason::BrokerShutdown => "broker_shutdown",
        RoomCloseReason::IdleTimeout => "idle_timeout",
        RoomCloseReason::RelayBackpressure => "relay_backpressure",
        RoomCloseReason::ProtocolError => "protocol_error",
    }
}

const fn attachment_abort_reason_index(reason: AttachmentAbortReason) -> usize {
    match reason {
        AttachmentAbortReason::Rejected => 0,
        AttachmentAbortReason::TooLarge => 1,
        AttachmentAbortReason::InvalidMetadata => 2,
        AttachmentAbortReason::InvalidChunk => 3,
        AttachmentAbortReason::WindowExceeded => 4,
        AttachmentAbortReason::IntegrityMismatch => 5,
        AttachmentAbortReason::Timeout => 6,
        AttachmentAbortReason::HostUnavailable => 7,
        AttachmentAbortReason::StagingFailed => 8,
        AttachmentAbortReason::IngestFailed => 9,
        AttachmentAbortReason::UnsupportedTarget => 10,
        AttachmentAbortReason::NotFound => 11,
        AttachmentAbortReason::NotRegularFile => 12,
        AttachmentAbortReason::UnsafeType => 13,
        AttachmentAbortReason::ReadFailed => 14,
        AttachmentAbortReason::ReceiverUnavailable => 15,
        AttachmentAbortReason::OpenFailed => 16,
    }
}

const fn attachment_abort_reason_label(reason: AttachmentAbortReason) -> &'static str {
    match reason {
        AttachmentAbortReason::Rejected => "rejected",
        AttachmentAbortReason::TooLarge => "too_large",
        AttachmentAbortReason::InvalidMetadata => "invalid_metadata",
        AttachmentAbortReason::InvalidChunk => "invalid_chunk",
        AttachmentAbortReason::WindowExceeded => "window_exceeded",
        AttachmentAbortReason::IntegrityMismatch => "integrity_mismatch",
        AttachmentAbortReason::Timeout => "timeout",
        AttachmentAbortReason::HostUnavailable => "host_unavailable",
        AttachmentAbortReason::StagingFailed => "staging_failed",
        AttachmentAbortReason::IngestFailed => "ingest_failed",
        AttachmentAbortReason::UnsupportedTarget => "unsupported_target",
        AttachmentAbortReason::NotFound => "not_found",
        AttachmentAbortReason::NotRegularFile => "not_regular_file",
        AttachmentAbortReason::UnsafeType => "unsafe_type",
        AttachmentAbortReason::ReadFailed => "read_failed",
        AttachmentAbortReason::ReceiverUnavailable => "receiver_unavailable",
        AttachmentAbortReason::OpenFailed => "open_failed",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prometheus_output_uses_only_fixed_labels_and_exact_gauges() {
        let metrics = BrokerMetrics::default();
        metrics.join_rejected(ProtocolErrorCode::InviteInvalid);
        metrics.attachment_aborted(AttachmentAbortReason::Timeout);
        metrics.relayed(RelayDirection::JoinerToHost, 123);
        let output = metrics.render(BrokerGauges {
            ws_connections_open: 3,
            rooms_open: 1,
            joiners_connected: 2,
            attachment_inflight: 1,
            buffered_relay_bytes: 456,
        });

        assert!(output.contains("broker_ws_connections_open 3\n"));
        assert!(output.contains("broker_join_reject_total{code=\"invite_invalid\"} 1\n"));
        assert!(output.contains("broker_attachment_abort_total{reason=\"timeout\"} 1\n"));
        assert!(output.contains("broker_bytes_relayed_total{direction=\"joiner_to_host\"} 123\n"));
        assert!(output.contains("broker_attachment_result_total{ok=\"unknown\"} 0\n"));
        assert!(!output.contains("sid="));
        assert!(!output.contains("client_id="));
    }

    #[test]
    fn relay_traffic_snapshots_preserve_direction_and_fanout_counts() {
        let room = RoomTraffic::default();
        room.relayed(RelayDirection::HostToJoiner, 100);
        room.relayed(RelayDirection::HostToJoiner, 100);
        room.relayed(RelayDirection::JoinerToHost, 25);

        assert_eq!(
            room.snapshot(),
            RelayTrafficSnapshot {
                host_to_joiner: DirectionTrafficSnapshot {
                    frames: 2,
                    bytes: 200,
                },
                joiner_to_host: DirectionTrafficSnapshot {
                    frames: 1,
                    bytes: 25,
                },
            }
        );
    }
}
