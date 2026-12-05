//! Bounded compressed terminal bootstrap reusing Live Share's validated codec.

use base64::{Engine as _, engine::general_purpose::STANDARD};
use muxdock_share_proto::{
    snapshot::TerminalBootstrapV1,
    snapshot_codec::{SnapshotCodecError, SnapshotDescriptorV1, decode_snapshot, encode_snapshot},
};
use serde::{Deserialize, Serialize};
use std::{error::Error, fmt};
use zeroize::Zeroizing;

use crate::crypto::{decode_hex, encode_hex};

#[derive(Debug)]
pub enum SnapshotPayloadError {
    Encoding,
    Codec(SnapshotCodecError),
}
impl fmt::Display for SnapshotPayloadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Encoding => f.write_str("invalid terminal bootstrap encoding"),
            Self::Codec(error) => error.fmt(f),
        }
    }
}
impl Error for SnapshotPayloadError {}
impl From<SnapshotCodecError> for SnapshotPayloadError {
    fn from(error: SnapshotCodecError) -> Self {
        Self::Codec(error)
    }
}

/// JSON-safe postcard/zlib bootstrap, bounded at 8 MiB compressed / 64 MiB decoded.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotPayload {
    pub format_version: u16,
    pub compressed_size: u64,
    pub decoded_size: u64,
    pub sha256: String,
    pub compressed_base64: String,
}

impl fmt::Debug for SnapshotPayload {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SnapshotPayload")
            .field("format_version", &self.format_version)
            .field("compressed_size", &self.compressed_size)
            .field("decoded_size", &self.decoded_size)
            .finish_non_exhaustive()
    }
}

impl SnapshotPayload {
    /// Validate and compress a semantic bootstrap for the encrypted JSON channel.
    /// # Errors
    /// Rejects invalid terminal state or oversized encoded/decoded data.
    pub fn encode(snapshot: &TerminalBootstrapV1) -> Result<Self, SnapshotPayloadError> {
        let encoded = encode_snapshot(snapshot)?;
        let descriptor = encoded.descriptor();
        Ok(Self {
            format_version: descriptor.format_version,
            compressed_size: descriptor.compressed_size,
            decoded_size: descriptor.decoded_size,
            sha256: encode_hex(&descriptor.sha256),
            compressed_base64: STANDARD.encode(encoded.compressed_bytes()),
        })
    }

    /// Check the metadata and the encoded length without decompressing.
    /// # Errors
    /// Rejects bad metadata, out-of-range sizes or a base64 length mismatch.
    pub fn descriptor(&self) -> Result<SnapshotDescriptorV1, SnapshotPayloadError> {
        let sha256 = decode_hex(&self.sha256, 32)
            .map_err(|_| SnapshotPayloadError::Encoding)?
            .try_into()
            .map_err(|_| SnapshotPayloadError::Encoding)?;
        let descriptor = SnapshotDescriptorV1 {
            format_version: self.format_version,
            compressed_size: self.compressed_size,
            decoded_size: self.decoded_size,
            sha256,
        };
        descriptor.validate()?;
        let compressed_size =
            usize::try_from(self.compressed_size).map_err(|_| SnapshotPayloadError::Encoding)?;
        if self.compressed_base64.len() != compressed_size.div_ceil(3) * 4 {
            return Err(SnapshotPayloadError::Encoding);
        }
        Ok(descriptor)
    }

    /// Validate sizes/hash and decompress using the existing bounded codec.
    /// # Errors
    /// Rejects bad metadata, base64, hashes, compression or terminal state.
    pub fn decode(&self) -> Result<TerminalBootstrapV1, SnapshotPayloadError> {
        let descriptor = self.descriptor()?;
        let bytes = Zeroizing::new(
            STANDARD
                .decode(&self.compressed_base64)
                .map_err(|_| SnapshotPayloadError::Encoding)?,
        );
        Ok(decode_snapshot(&bytes, descriptor)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn payload() -> SnapshotPayload {
        SnapshotPayload {
            format_version: muxdock_share_proto::SNAPSHOT_FORMAT_VERSION,
            compressed_size: 1,
            decoded_size: 1,
            sha256: "00".repeat(32),
            compressed_base64: "AA==".into(),
        }
    }

    #[test]
    fn rejects_decompression_bomb_metadata_before_allocating_or_decoding_base64() {
        let mut payload = payload();
        payload.decoded_size = muxdock_share_proto::SNAPSHOT_MAX_DECODED_BYTES + 1;
        payload.compressed_base64 = "invalid encoding".into();
        assert!(matches!(
            payload.decode(),
            Err(SnapshotPayloadError::Codec(
                SnapshotCodecError::DecodedTooLarge
            ))
        ));
        payload.decoded_size = 1;
        payload.compressed_size = muxdock_share_proto::SNAPSHOT_MAX_COMPRESSED_BYTES + 1;
        assert!(matches!(
            payload.decode(),
            Err(SnapshotPayloadError::Codec(
                SnapshotCodecError::CompressedTooLarge
            ))
        ));
    }

    #[test]
    fn rejects_base64_size_mismatch_before_decompression() {
        let mut payload = payload();
        payload.compressed_base64 = "A".repeat(1024);
        assert!(matches!(
            payload.descriptor(),
            Err(SnapshotPayloadError::Encoding)
        ));
        assert!(matches!(
            payload.decode(),
            Err(SnapshotPayloadError::Encoding)
        ));
        payload.compressed_base64 = "AA==".into();
        assert!(payload.decode().is_err());
    }

    #[test]
    fn bootstrap_debug_does_not_expose_terminal_contents() {
        let mut payload = payload();
        payload.compressed_base64 = "PRIVATE_TERMINAL_DATA".into();
        assert!(!format!("{payload:?}").contains("PRIVATE_TERMINAL_DATA"));
    }
}
