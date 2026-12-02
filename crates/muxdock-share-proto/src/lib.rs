//! Shared wire types and bounded codecs for brokered `MuxDock` sessions.
//!
//! This crate deliberately has no dependency on terminal, UI, platform, SSH,
//! or application crates. Both `MuxDock` clients and the broker use it.

pub mod bootstrap;
pub mod control;
pub mod crypto;
pub mod error;
pub mod execution;
pub mod execution_state;
pub mod ids;
pub mod invite;
pub mod output_codec;
pub mod payload;
pub mod sealed;
pub mod snapshot;
pub mod snapshot_codec;

/// Major version of the broker control and sealed-envelope protocol.
pub const SHARE_PROTOCOL_VERSION: u16 = 10;

/// Version of the semantic terminal bootstrap schema.
pub const SNAPSHOT_FORMAT_VERSION: u16 = 2;

/// Maximum UTF-8 JSON control-frame size accepted by the sharing protocol.
pub const CONTROL_FRAME_MAX_BYTES: usize = 64 * 1024;

/// Maximum complete binary sealed-frame size accepted by the sharing protocol.
pub const SEALED_FRAME_MAX_BYTES: usize = 512 * 1024;

/// Maximum plaintext terminal-output or bulk-data chunk size.
pub const BULK_CHUNK_MAX_BYTES: usize = 64 * 1024;

/// Maximum atomic joiner-input frame size.
pub const VIEWER_INPUT_MAX_BYTES: usize = 256 * 1024;

/// Maximum attachment size in the sharing protocol.
pub const ATTACHMENT_MAX_BYTES: u64 = 100 * 1024 * 1024;

/// Maximum host-granted attachment credit window in the sharing protocol.
pub const ATTACHMENT_CREDIT_MAX_CHUNKS: u32 = 64;

/// Maximum UTF-8 bytes in one encrypted host file-fetch path token.
pub const FILE_FETCH_TEXT_MAX_BYTES: usize = 8192;

/// Maximum encoded invite length accepted before URL parsing.
pub const INVITE_MAX_BYTES: usize = 8 * 1024;

/// Maximum compressed terminal bootstrap size.
pub const SNAPSHOT_MAX_COMPRESSED_BYTES: u64 = 8 * 1024 * 1024;

/// Maximum decoded terminal bootstrap size.
pub const SNAPSHOT_MAX_DECODED_BYTES: u64 = 64 * 1024 * 1024;

/// Plaintext bytes in each compressed terminal-snapshot chunk.
pub const SNAPSHOT_CHUNK_BYTES: usize = 64 * 1024;

/// Maximum complete sealed terminal frames buffered for one joining client.
pub const BOOTSTRAP_BUFFER_MAX_FRAMES: usize = 4096;

/// Maximum complete sealed terminal-frame bytes buffered for one joining client.
pub const BOOTSTRAP_BUFFER_MAX_BYTES: usize = 4 * 1024 * 1024;
