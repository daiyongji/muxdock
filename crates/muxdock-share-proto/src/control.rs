use crate::{
    CONTROL_FRAME_MAX_BYTES, SHARE_PROTOCOL_VERSION,
    error::{AttachmentAbortReason, ProtocolErrorCode, ProtocolVersionError, RoomCloseReason},
    ids::{ClientId, HostResumeToken, JoinToken, SessionId, TransferId},
    payload::TerminalSeq,
};
use serde::{Deserialize, Serialize};
use std::{error::Error as StdError, fmt};

/// Connection role enforced by the broker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectionRole {
    Unauthenticated,
    Host,
    Joiner,
}

/// Broker-visible phase of one attached joiner.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JoinerPhase {
    Bootstrapping,
    Active,
}

impl JoinerPhase {
    /// Whether viewer input and attachment routes may be accepted.
    #[must_use]
    pub const fn accepts_interactive_traffic(self) -> bool {
        matches!(self, Self::Active)
    }
}

/// Presence information that contains no terminal or session content.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClientPresence {
    pub client_id: ClientId,
    pub phase: JoinerPhase,
}

/// Versioned broker control-plane messages carried in WebSocket text frames.
#[derive(Debug, Clone)]
pub enum ControlFrameV1 {
    /// Open a broker room for Agent Bridge execution without a terminal.
    BridgeOpen {
        protocol_version: u16,
    },
    HostOpen {
        protocol_version: u16,
        allow_input: bool,
    },
    HostOpenOk {
        sid: SessionId,
        token: JoinToken,
        resume_token: HostResumeToken,
        attachment_credit_chunks: u32,
    },
    HostResume {
        protocol_version: u16,
        sid: SessionId,
        resume_token: HostResumeToken,
        last_terminal_seq: TerminalSeq,
    },
    HostResumeOk {
        sid: SessionId,
        attachment_credit_chunks: u32,
    },
    HostRotateInvite {
        sid: SessionId,
    },
    HostRotateInviteOk {
        sid: SessionId,
        token: JoinToken,
    },
    /// Join an Agent Bridge room as the single Client Executor.
    BridgeJoin {
        protocol_version: u16,
        sid: SessionId,
        token: JoinToken,
    },
    Join {
        protocol_version: u16,
        sid: SessionId,
        token: JoinToken,
    },
    Probe {
        protocol_version: u16,
        sid: SessionId,
        token: JoinToken,
    },
    ProbeOk {
        sid: SessionId,
        can_join: bool,
    },
    JoinOk {
        sid: SessionId,
        client_id: ClientId,
        attachment_credit_chunks: u32,
    },
    ViewerJoined {
        sid: SessionId,
        client_id: ClientId,
    },
    ViewerLeft {
        sid: SessionId,
        client_id: ClientId,
    },
    PresenceChanged {
        sid: SessionId,
        clients: Vec<ClientPresence>,
    },
    HostClose {
        sid: SessionId,
    },
    Closed {
        sid: SessionId,
        reason: RoomCloseReason,
    },
    AttachmentAborted {
        sid: SessionId,
        client_id: ClientId,
        transfer_id: TransferId,
        reason: AttachmentAbortReason,
    },
    Error {
        code: ProtocolErrorCode,
    },
    Ping,
    Pong,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ControlWireV1 {
    BridgeOpen(ProtocolFields),
    HostOpen(HostOpenFields),
    HostOpenOk(HostOpenOkFields),
    HostResume(HostResumeFields),
    HostResumeOk(HostResumeOkFields),
    HostRotateInvite(SessionFields),
    HostRotateInviteOk(HostRotateInviteOkFields),
    BridgeJoin(JoinFields),
    Join(JoinFields),
    Probe(JoinFields),
    ProbeOk(ProbeOkFields),
    JoinOk(JoinOkFields),
    ViewerJoined(ClientFields),
    ViewerLeft(ClientFields),
    PresenceChanged(PresenceChangedFields),
    HostClose(SessionFields),
    Closed(ClosedFields),
    AttachmentAborted(AttachmentAbortedFields),
    Error(ErrorFields),
    Ping(EmptyFields),
    Pong(EmptyFields),
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct HostOpenFields {
    protocol_version: u16,
    allow_input: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProtocolFields {
    protocol_version: u16,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct HostOpenOkFields {
    sid: SessionId,
    token: JoinToken,
    resume_token: HostResumeToken,
    attachment_credit_chunks: u32,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct HostResumeFields {
    protocol_version: u16,
    sid: SessionId,
    resume_token: HostResumeToken,
    last_terminal_seq: TerminalSeq,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct HostResumeOkFields {
    sid: SessionId,
    attachment_credit_chunks: u32,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct HostRotateInviteOkFields {
    sid: SessionId,
    token: JoinToken,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SessionFields {
    sid: SessionId,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct JoinFields {
    protocol_version: u16,
    sid: SessionId,
    token: JoinToken,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProbeOkFields {
    sid: SessionId,
    can_join: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct JoinOkFields {
    sid: SessionId,
    client_id: ClientId,
    attachment_credit_chunks: u32,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ClientFields {
    sid: SessionId,
    client_id: ClientId,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PresenceChangedFields {
    sid: SessionId,
    clients: Vec<ClientPresence>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ClosedFields {
    sid: SessionId,
    reason: RoomCloseReason,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct AttachmentAbortedFields {
    sid: SessionId,
    client_id: ClientId,
    transfer_id: TransferId,
    reason: AttachmentAbortReason,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ErrorFields {
    code: ProtocolErrorCode,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct EmptyFields {}

impl From<&ControlFrameV1> for ControlWireV1 {
    // Keeping the exhaustive control schema match together makes wire review safer.
    #[allow(clippy::too_many_lines)]
    fn from(value: &ControlFrameV1) -> Self {
        match value {
            ControlFrameV1::BridgeOpen { protocol_version } => Self::BridgeOpen(ProtocolFields {
                protocol_version: *protocol_version,
            }),
            ControlFrameV1::HostOpen {
                protocol_version,
                allow_input,
            } => Self::HostOpen(HostOpenFields {
                protocol_version: *protocol_version,
                allow_input: *allow_input,
            }),
            ControlFrameV1::HostOpenOk {
                sid,
                token,
                resume_token,
                attachment_credit_chunks,
            } => Self::HostOpenOk(HostOpenOkFields {
                sid: *sid,
                token: token.clone(),
                resume_token: resume_token.clone(),
                attachment_credit_chunks: *attachment_credit_chunks,
            }),
            ControlFrameV1::HostResume {
                protocol_version,
                sid,
                resume_token,
                last_terminal_seq,
            } => Self::HostResume(HostResumeFields {
                protocol_version: *protocol_version,
                sid: *sid,
                resume_token: resume_token.clone(),
                last_terminal_seq: *last_terminal_seq,
            }),
            ControlFrameV1::HostResumeOk {
                sid,
                attachment_credit_chunks,
            } => Self::HostResumeOk(HostResumeOkFields {
                sid: *sid,
                attachment_credit_chunks: *attachment_credit_chunks,
            }),
            ControlFrameV1::HostRotateInvite { sid } => {
                Self::HostRotateInvite(SessionFields { sid: *sid })
            }
            ControlFrameV1::HostRotateInviteOk { sid, token } => {
                Self::HostRotateInviteOk(HostRotateInviteOkFields {
                    sid: *sid,
                    token: token.clone(),
                })
            }
            ControlFrameV1::BridgeJoin {
                protocol_version,
                sid,
                token,
            } => Self::BridgeJoin(JoinFields {
                protocol_version: *protocol_version,
                sid: *sid,
                token: token.clone(),
            }),
            ControlFrameV1::Join {
                protocol_version,
                sid,
                token,
            } => Self::Join(JoinFields {
                protocol_version: *protocol_version,
                sid: *sid,
                token: token.clone(),
            }),
            ControlFrameV1::Probe {
                protocol_version,
                sid,
                token,
            } => Self::Probe(JoinFields {
                protocol_version: *protocol_version,
                sid: *sid,
                token: token.clone(),
            }),
            ControlFrameV1::ProbeOk { sid, can_join } => Self::ProbeOk(ProbeOkFields {
                sid: *sid,
                can_join: *can_join,
            }),
            ControlFrameV1::JoinOk {
                sid,
                client_id,
                attachment_credit_chunks,
            } => Self::JoinOk(JoinOkFields {
                sid: *sid,
                client_id: *client_id,
                attachment_credit_chunks: *attachment_credit_chunks,
            }),
            ControlFrameV1::ViewerJoined { sid, client_id } => Self::ViewerJoined(ClientFields {
                sid: *sid,
                client_id: *client_id,
            }),
            ControlFrameV1::ViewerLeft { sid, client_id } => Self::ViewerLeft(ClientFields {
                sid: *sid,
                client_id: *client_id,
            }),
            ControlFrameV1::PresenceChanged { sid, clients } => {
                Self::PresenceChanged(PresenceChangedFields {
                    sid: *sid,
                    clients: clients.clone(),
                })
            }
            ControlFrameV1::HostClose { sid } => Self::HostClose(SessionFields { sid: *sid }),
            ControlFrameV1::Closed { sid, reason } => Self::Closed(ClosedFields {
                sid: *sid,
                reason: *reason,
            }),
            ControlFrameV1::AttachmentAborted {
                sid,
                client_id,
                transfer_id,
                reason,
            } => Self::AttachmentAborted(AttachmentAbortedFields {
                sid: *sid,
                client_id: *client_id,
                transfer_id: *transfer_id,
                reason: *reason,
            }),
            ControlFrameV1::Error { code } => Self::Error(ErrorFields { code: *code }),
            ControlFrameV1::Ping => Self::Ping(EmptyFields {}),
            ControlFrameV1::Pong => Self::Pong(EmptyFields {}),
        }
    }
}

impl From<ControlWireV1> for ControlFrameV1 {
    fn from(value: ControlWireV1) -> Self {
        match value {
            ControlWireV1::BridgeOpen(fields) => Self::BridgeOpen {
                protocol_version: fields.protocol_version,
            },
            ControlWireV1::HostOpen(fields) => Self::HostOpen {
                protocol_version: fields.protocol_version,
                allow_input: fields.allow_input,
            },
            ControlWireV1::HostOpenOk(fields) => Self::HostOpenOk {
                sid: fields.sid,
                token: fields.token,
                resume_token: fields.resume_token,
                attachment_credit_chunks: fields.attachment_credit_chunks,
            },
            ControlWireV1::HostResume(fields) => Self::HostResume {
                protocol_version: fields.protocol_version,
                sid: fields.sid,
                resume_token: fields.resume_token,
                last_terminal_seq: fields.last_terminal_seq,
            },
            ControlWireV1::HostResumeOk(fields) => Self::HostResumeOk {
                sid: fields.sid,
                attachment_credit_chunks: fields.attachment_credit_chunks,
            },
            ControlWireV1::HostRotateInvite(fields) => Self::HostRotateInvite { sid: fields.sid },
            ControlWireV1::HostRotateInviteOk(fields) => Self::HostRotateInviteOk {
                sid: fields.sid,
                token: fields.token,
            },
            ControlWireV1::BridgeJoin(fields) => Self::BridgeJoin {
                protocol_version: fields.protocol_version,
                sid: fields.sid,
                token: fields.token,
            },
            ControlWireV1::Join(fields) => Self::Join {
                protocol_version: fields.protocol_version,
                sid: fields.sid,
                token: fields.token,
            },
            ControlWireV1::Probe(fields) => Self::Probe {
                protocol_version: fields.protocol_version,
                sid: fields.sid,
                token: fields.token,
            },
            ControlWireV1::ProbeOk(fields) => Self::ProbeOk {
                sid: fields.sid,
                can_join: fields.can_join,
            },
            ControlWireV1::JoinOk(fields) => Self::JoinOk {
                sid: fields.sid,
                client_id: fields.client_id,
                attachment_credit_chunks: fields.attachment_credit_chunks,
            },
            ControlWireV1::ViewerJoined(fields) => Self::ViewerJoined {
                sid: fields.sid,
                client_id: fields.client_id,
            },
            ControlWireV1::ViewerLeft(fields) => Self::ViewerLeft {
                sid: fields.sid,
                client_id: fields.client_id,
            },
            ControlWireV1::PresenceChanged(fields) => Self::PresenceChanged {
                sid: fields.sid,
                clients: fields.clients,
            },
            ControlWireV1::HostClose(fields) => Self::HostClose { sid: fields.sid },
            ControlWireV1::Closed(fields) => Self::Closed {
                sid: fields.sid,
                reason: fields.reason,
            },
            ControlWireV1::AttachmentAborted(fields) => Self::AttachmentAborted {
                sid: fields.sid,
                client_id: fields.client_id,
                transfer_id: fields.transfer_id,
                reason: fields.reason,
            },
            ControlWireV1::Error(fields) => Self::Error { code: fields.code },
            ControlWireV1::Ping(_) => Self::Ping,
            ControlWireV1::Pong(_) => Self::Pong,
        }
    }
}

impl ControlFrameV1 {
    /// Validate the major version on initial room-open, join, and probe requests.
    ///
    /// # Errors
    ///
    /// Returns [`ProtocolVersionError`] when an initial request advertises a
    /// protocol version other than [`SHARE_PROTOCOL_VERSION`].
    pub fn validate_protocol(&self) -> Result<(), ProtocolVersionError> {
        let received = match self {
            Self::BridgeOpen { protocol_version }
            | Self::BridgeJoin {
                protocol_version, ..
            }
            | Self::HostOpen {
                protocol_version, ..
            }
            | Self::HostResume {
                protocol_version, ..
            }
            | Self::Join {
                protocol_version, ..
            }
            | Self::Probe {
                protocol_version, ..
            } => *protocol_version,
            _ => return Ok(()),
        };
        if received == SHARE_PROTOCOL_VERSION {
            Ok(())
        } else {
            Err(ProtocolVersionError {
                expected: SHARE_PROTOCOL_VERSION,
                received,
            })
        }
    }
}

/// Bounded JSON control-frame codec failure.
#[derive(Debug)]
pub enum CodecError {
    TooLarge,
    InvalidJson(serde_json::Error),
}

impl fmt::Display for CodecError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLarge => f.write_str("control frame exceeds the protocol limit"),
            Self::InvalidJson(_) => f.write_str("control frame is not valid protocol JSON"),
        }
    }
}

impl StdError for CodecError {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        match self {
            Self::TooLarge => None,
            Self::InvalidJson(error) => Some(error),
        }
    }
}

impl From<serde_json::Error> for CodecError {
    fn from(value: serde_json::Error) -> Self {
        Self::InvalidJson(value)
    }
}

/// Encode one strict, bounded JSON text control frame.
///
/// # Errors
///
/// Returns [`CodecError::TooLarge`] if the encoded frame exceeds the protocol
/// cap, or [`CodecError::InvalidJson`] if serialization fails.
pub fn encode(frame: &ControlFrameV1) -> Result<String, CodecError> {
    let encoded = serde_json::to_string(&ControlWireV1::from(frame))?;
    if encoded.len() > CONTROL_FRAME_MAX_BYTES {
        return Err(CodecError::TooLarge);
    }
    Ok(encoded)
}

/// Decode one strict, bounded JSON text control frame.
///
/// # Errors
///
/// Returns [`CodecError::TooLarge`] before parsing an oversized frame, or
/// [`CodecError::InvalidJson`] for malformed, duplicate, or unknown fields.
pub fn decode(bytes: &[u8]) -> Result<ControlFrameV1, CodecError> {
    if bytes.len() > CONTROL_FRAME_MAX_BYTES {
        return Err(CodecError::TooLarge);
    }
    serde_json::from_slice::<ControlWireV1>(bytes)
        .map(ControlFrameV1::from)
        .map_err(Into::into)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::{CodecError, ControlFrameV1, JoinerPhase, decode, encode};
    use crate::{
        CONTROL_FRAME_MAX_BYTES, SHARE_PROTOCOL_VERSION,
        error::{AttachmentAbortReason, ProtocolErrorCode},
        ids::{ClientId, HostResumeToken, JoinToken, SessionId, TransferId},
        payload::TerminalSeq,
    };

    #[test]
    fn protocol_version_tracks_current_wire_schema() {
        assert_eq!(SHARE_PROTOCOL_VERSION, 10);
    }

    #[test]
    fn only_active_joiners_accept_interactive_traffic() {
        assert!(!JoinerPhase::Bootstrapping.accepts_interactive_traffic());
        assert!(JoinerPhase::Active.accepts_interactive_traffic());
    }

    #[test]
    fn host_open_round_trips_with_protocol_version() {
        let frame = ControlFrameV1::HostOpen {
            protocol_version: SHARE_PROTOCOL_VERSION,
            allow_input: true,
        };
        let encoded = encode(&frame).unwrap();
        let decoded = decode(encoded.as_bytes()).unwrap();
        assert!(matches!(
            decoded,
            ControlFrameV1::HostOpen {
                protocol_version: SHARE_PROTOCOL_VERSION,
                allow_input: true
            }
        ));
        decoded.validate_protocol().unwrap();
    }

    #[test]
    fn bridge_open_and_join_round_trip_with_protocol_version() {
        let sid = SessionId::from_bytes([0x21; 16]);
        let token = JoinToken::from_bytes([0x22; 32]);
        let open = ControlFrameV1::BridgeOpen {
            protocol_version: SHARE_PROTOCOL_VERSION,
        };
        let decoded = decode(encode(&open).unwrap().as_bytes()).unwrap();
        assert!(matches!(
            decoded,
            ControlFrameV1::BridgeOpen {
                protocol_version: SHARE_PROTOCOL_VERSION
            }
        ));
        decoded.validate_protocol().unwrap();

        let join = ControlFrameV1::BridgeJoin {
            protocol_version: SHARE_PROTOCOL_VERSION,
            sid,
            token,
        };
        let decoded = decode(encode(&join).unwrap().as_bytes()).unwrap();
        assert!(matches!(decoded, ControlFrameV1::BridgeJoin { sid: actual, .. } if actual == sid));
        decoded.validate_protocol().unwrap();
    }

    #[test]
    fn host_open_ok_has_no_invite_expiry() {
        let frame = ControlFrameV1::HostOpenOk {
            sid: SessionId::from_bytes([0x11; 16]),
            token: JoinToken::from_bytes([0x22; 32]),
            resume_token: HostResumeToken::from_bytes([0x33; 32]),
            attachment_credit_chunks: 8,
        };
        let encoded = encode(&frame).unwrap();
        assert!(!encoded.contains("expires"));
        assert!(!encoded.contains("expiry"));
        assert!(matches!(
            decode(encoded.as_bytes()).unwrap(),
            ControlFrameV1::HostOpenOk {
                attachment_credit_chunks: 8,
                ..
            }
        ));
    }

    #[test]
    fn host_resume_round_trips_with_terminal_cut_and_redacted_token_type() {
        let sid = SessionId::from_bytes([0x11; 16]);
        let resume_token = HostResumeToken::from_bytes([0x44; 32]);
        let encoded = encode(&ControlFrameV1::HostResume {
            protocol_version: SHARE_PROTOCOL_VERSION,
            sid,
            resume_token,
            last_terminal_seq: TerminalSeq::new(91),
        })
        .unwrap();
        assert!(!encoded.contains("HostResumeToken"));
        let decoded = decode(encoded.as_bytes()).unwrap();
        decoded.validate_protocol().unwrap();
        assert!(matches!(
            decoded,
            ControlFrameV1::HostResume {
                sid: decoded_sid,
                last_terminal_seq,
                ..
            } if decoded_sid == sid && last_terminal_seq == TerminalSeq::new(91)
        ));
    }

    #[test]
    fn join_round_trips_with_protocol_version() {
        let sid = SessionId::from_bytes([0x11; 16]);
        let token = JoinToken::from_bytes([0x22; 32]);
        let frame = ControlFrameV1::Join {
            protocol_version: SHARE_PROTOCOL_VERSION,
            sid,
            token,
        };
        let encoded = encode(&frame).unwrap();
        assert!(!encoded.contains("JoinToken"));
        let decoded = decode(encoded.as_bytes()).unwrap();
        decoded.validate_protocol().unwrap();
        match decoded {
            ControlFrameV1::Join {
                sid: decoded_sid,
                token: decoded_token,
                ..
            } => {
                assert_eq!(decoded_sid, sid);
                assert_eq!(decoded_token.expose_secret(), &[0x22; 32]);
            }
            _ => unreachable!(),
        }
    }

    #[test]
    fn join_ok_advertises_receiver_attachment_credit() {
        let frame = ControlFrameV1::JoinOk {
            sid: SessionId::from_bytes([0x41; 16]),
            client_id: ClientId::from_bytes([0x42; 16]),
            attachment_credit_chunks: 7,
        };
        assert!(matches!(
            decode(encode(&frame).unwrap().as_bytes()).unwrap(),
            ControlFrameV1::JoinOk {
                attachment_credit_chunks: 7,
                ..
            }
        ));
    }

    #[test]
    fn availability_probe_round_trips_with_protocol_version() {
        let sid = SessionId::from_bytes([0x31; 16]);
        let token = JoinToken::from_bytes([0x32; 32]);
        let encoded = encode(&ControlFrameV1::Probe {
            protocol_version: SHARE_PROTOCOL_VERSION,
            sid,
            token,
        })
        .unwrap();
        let decoded = decode(encoded.as_bytes()).unwrap();
        decoded.validate_protocol().unwrap();
        assert!(matches!(
            decoded,
            ControlFrameV1::Probe {
                sid: decoded_sid,
                ..
            } if decoded_sid == sid
        ));

        let encoded = encode(&ControlFrameV1::ProbeOk {
            sid,
            can_join: false,
        })
        .unwrap();
        assert!(matches!(
            decode(encoded.as_bytes()).unwrap(),
            ControlFrameV1::ProbeOk {
                sid: decoded_sid,
                can_join: false,
            } if decoded_sid == sid
        ));
    }

    #[test]
    fn unknown_or_mismatched_protocol_is_typed() {
        let frame = ControlFrameV1::HostOpen {
            protocol_version: 99,
            allow_input: true,
        };
        let error = frame.validate_protocol().unwrap_err();
        assert_eq!(error.expected, SHARE_PROTOCOL_VERSION);
        assert_eq!(error.received, 99);
    }

    #[test]
    fn control_decoder_rejects_oversized_unknown_or_duplicate_fields() {
        let oversized = vec![b' '; CONTROL_FRAME_MAX_BYTES + 1];
        assert!(matches!(decode(&oversized), Err(CodecError::TooLarge)));

        let unknown = br#"{"type":"ping","unexpected":true}"#;
        assert!(matches!(decode(unknown), Err(CodecError::InvalidJson(_))));

        let duplicate =
            br#"{"type":"host_open","protocol_version":1,"protocol_version":1,"allow_input":true}"#;
        assert!(matches!(decode(duplicate), Err(CodecError::InvalidJson(_))));
    }

    #[test]
    fn error_code_round_trips_without_free_form_matching() {
        let frame = ControlFrameV1::Error {
            code: ProtocolErrorCode::HostCongested,
        };
        let encoded = encode(&frame).unwrap();
        assert_eq!(encoded, r#"{"type":"error","code":"host_congested"}"#);
        assert!(matches!(
            decode(encoded.as_bytes()).unwrap(),
            ControlFrameV1::Error {
                code: ProtocolErrorCode::HostCongested
            }
        ));
    }

    #[test]
    fn attachment_abort_round_trips_without_protected_metadata() {
        let frame = ControlFrameV1::AttachmentAborted {
            sid: SessionId::from_bytes([0x31; 16]),
            client_id: ClientId::from_bytes([0x32; 16]),
            transfer_id: TransferId::from_bytes([0x33; 16]),
            reason: AttachmentAbortReason::Timeout,
        };
        let encoded = encode(&frame).unwrap();
        assert!(!encoded.contains("filename"));
        assert!(matches!(
            decode(encoded.as_bytes()).unwrap(),
            ControlFrameV1::AttachmentAborted {
                reason: AttachmentAbortReason::Timeout,
                ..
            }
        ));
    }

    #[test]
    fn control_decode_error_never_echoes_join_token() {
        let bearer = "this-is-a-secret-token-that-must-not-be-echoed";
        let raw =
            format!(r#"{{"type":"join","protocol_version":1,"sid":"bad","token":"{bearer}"}}"#);
        let error = decode(raw.as_bytes()).unwrap_err();
        assert!(!error.to_string().contains(bearer));
        assert!(!format!("{error:?}").contains(bearer));
    }
}
