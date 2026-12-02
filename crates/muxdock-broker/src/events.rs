use std::time::{SystemTime, UNIX_EPOCH};

use muxdock_share_proto::{
    error::{AttachmentAbortReason, BootstrapFailureReason, ProtocolErrorCode, RoomCloseReason},
    ids::{ClientId, SessionId, TransferId},
};
use serde::Serialize;

use crate::{
    core::ConnectionId,
    metrics::{BackpressureAction, ConnectionRole, RateLimitScope, RelayTrafficSnapshot},
};

#[derive(Debug, Serialize)]
struct EventRecord {
    timestamp_ms: u64,
    #[serde(flatten)]
    detail: EventDetail,
}

#[derive(Debug, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum EventDetail {
    HostRoomOpened {
        sid: SessionId,
        conn_id: u64,
    },
    JoinAccepted {
        sid: SessionId,
        conn_id: u64,
        client_id: ClientId,
    },
    JoinRejected {
        sid: SessionId,
        conn_id: u64,
        code: ProtocolErrorCode,
    },
    BootstrapCompleted {
        sid: SessionId,
        client_id: ClientId,
    },
    BootstrapFailed {
        sid: SessionId,
        client_id: ClientId,
        reason: BootstrapFailureReason,
    },
    InviteRotated {
        sid: SessionId,
        conn_id: u64,
    },
    HostDisconnected {
        sid: SessionId,
        conn_id: u64,
    },
    HostResumed {
        sid: SessionId,
        conn_id: u64,
    },
    /// Rooms written to the state file on graceful shutdown (ADR-0254).
    RoomsSaved {
        rooms: usize,
    },
    /// Rooms read back on start; `dropped` ones had outlived the host
    /// reconnect grace or no longer fit.
    RoomsRestored {
        rooms: usize,
        dropped: usize,
        offline_ms: u64,
    },
    RoomClosed {
        sid: SessionId,
        reason: RoomCloseReason,
        duration_ms: u64,
        traffic: RelayTrafficSnapshot,
    },
    AttachmentAborted {
        sid: SessionId,
        client_id: ClientId,
        transfer_id: TransferId,
        reason: AttachmentAbortReason,
        bytes: u64,
        duration_ms: u64,
    },
    AttachmentOffered {
        sid: SessionId,
        client_id: ClientId,
        transfer_id: TransferId,
        bytes: u64,
    },
    AttachmentCompleted {
        sid: SessionId,
        client_id: ClientId,
        transfer_id: TransferId,
        bytes: u64,
        duration_ms: u64,
    },
    RateLimitTriggered {
        conn_id: u64,
        scope: RateLimitScope,
    },
    BackpressureAction {
        conn_id: u64,
        action: BackpressureAction,
        conn_role: ConnectionRole,
    },
    ProtocolViolationDisconnect {
        conn_id: u64,
        code: ProtocolErrorCode,
    },
}

pub fn emit(detail: EventDetail) {
    if let Ok(encoded) = encode(detail, unix_timestamp_ms()) {
        eprintln!("{encoded}");
    }
}

fn encode(detail: EventDetail, timestamp_ms: u64) -> Result<String, serde_json::Error> {
    serde_json::to_string(&EventRecord {
        timestamp_ms,
        detail,
    })
}

pub const fn conn_id(connection_id: ConnectionId) -> u64 {
    connection_id.get()
}

fn unix_timestamp_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|duration| u64::try_from(duration.as_millis()).ok())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn structured_events_have_no_api_surface_for_secrets_or_attachment_metadata() {
        let encoded = encode(
            EventDetail::AttachmentAborted {
                sid: SessionId::from_bytes([1; 16]),
                client_id: ClientId::from_bytes([2; 16]),
                transfer_id: TransferId::from_bytes([3; 16]),
                reason: AttachmentAbortReason::Timeout,
                bytes: 4096,
                duration_ms: 250,
            },
            123,
        )
        .unwrap();

        assert!(encoded.contains("\"event\":\"attachment_aborted\""));
        assert!(encoded.contains("\"reason\":\"timeout\""));
        assert!(encoded.contains("\"bytes\":4096"));
        assert!(!encoded.contains("token"));
        assert!(!encoded.contains("room_key"));
        assert!(!encoded.contains("filename"));
        assert!(!encoded.contains("mime"));
        assert!(!encoded.contains("payload"));
        assert!(!encoded.contains("peer_ip"));

        let encoded = encode(
            EventDetail::RoomClosed {
                sid: SessionId::from_bytes([4; 16]),
                reason: RoomCloseReason::HostStopped,
                duration_ms: 1_500,
                traffic: RelayTrafficSnapshot {
                    host_to_joiner: crate::metrics::DirectionTrafficSnapshot {
                        frames: 2,
                        bytes: 8_192,
                    },
                    joiner_to_host: crate::metrics::DirectionTrafficSnapshot {
                        frames: 1,
                        bytes: 512,
                    },
                },
            },
            456,
        )
        .unwrap();
        assert!(encoded.contains("\"event\":\"room_closed\""));
        assert!(encoded.contains("\"duration_ms\":1500"));
        assert!(encoded.contains("\"host_to_joiner\":{\"frames\":2,\"bytes\":8192}"));
        assert!(!encoded.contains("token"));
    }
}
