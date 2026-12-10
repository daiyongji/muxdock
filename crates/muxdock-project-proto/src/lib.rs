//! Account-free shared-project protocol, isolated from session Live Share v9.
//!
//! Relays authenticate Host routing and forward opaque encrypted frames. Only
//! the Host authorizes project membership, session ownership and terminal input.

pub mod api;
pub mod crypto;
pub mod framing;
pub mod invite;
pub mod relay;
pub mod snapshot;
pub mod upload;

pub const PROJECT_PROTOCOL_VERSION: u16 = 1;
pub const PLAINTEXT_MAX_BYTES: usize = 12 * 1024 * 1024 - 4096;
pub const RELAY_FRAME_MAX_BYTES: usize = 512 * 1024;
pub const INPUT_MAX_BYTES: usize = 64 * 1024;
/// Largest transcript range one `ReadTranscript` answer carries (ADR-0287).
pub const TRANSCRIPT_READ_MAX_BYTES: usize = 256 * 1024;
