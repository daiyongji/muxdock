//! Public relay envelopes. Project capabilities and terminal data never appear here.

use crate::crypto::SealedFrame;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientToRelay {
    HostHello {
        version: u16,
        public_key: String,
    },
    HostProof {
        proof: String,
    },
    Join {
        version: u16,
        host_id: String,
        device_public_key: String,
        peer_nonce: String,
    },
    ToPeerHello {
        connection_id: String,
        host_nonce: String,
    },
    DisconnectPeer {
        connection_id: String,
    },
    /// Host-only reconciliation after best-effort peer lifecycle notices.
    ListPeers,
    ToHost {
        frame: SealedFrame,
    },
    ToPeer {
        connection_id: String,
        frame: SealedFrame,
    },
    ToPeerChunk {
        connection_id: String,
        seq: u64,
        nonce: String,
        total_len: u32,
        offset: u32,
        chunk: String,
    },
    Ping,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RelayToClient {
    Challenge {
        ephemeral_public_key: String,
        challenge: String,
    },
    HostReady {
        host_id: String,
    },
    PeerReady {
        connection_id: String,
    },
    PeerJoined {
        connection_id: String,
        device_public_key: String,
        peer_nonce: String,
    },
    HostHello {
        host_nonce: String,
    },
    PeerLeft {
        connection_id: String,
    },
    PeerList {
        connection_ids: Vec<String>,
    },
    FromPeer {
        connection_id: String,
        frame: SealedFrame,
    },
    FromHost {
        frame: SealedFrame,
    },
    FromHostChunk {
        seq: u64,
        nonce: String,
        total_len: u32,
        offset: u32,
        chunk: String,
    },
    Error {
        code: String,
        message: String,
    },
    Pong,
}
