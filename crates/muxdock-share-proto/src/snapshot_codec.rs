use crate::{
    SNAPSHOT_CHUNK_BYTES, SNAPSHOT_FORMAT_VERSION, SNAPSHOT_MAX_COMPRESSED_BYTES,
    SNAPSHOT_MAX_DECODED_BYTES,
    snapshot::{SnapshotValidationError, TerminalBootstrapV1},
};
use flate2::{Compression, Decompress, FlushDecompress, Status, write::ZlibEncoder};
use sha2::{Digest, Sha256};
use std::{
    error::Error as StdError,
    fmt,
    io::{self, Write},
    mem, slice,
};
use zeroize::{Zeroize, Zeroizing};

const COMPRESSION_BUFFER_BYTES: usize = 256 * 1024;
const DECOMPRESSION_BUFFER_BYTES: usize = 32 * 1024;

/// Authenticated metadata required to verify one compressed snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SnapshotDescriptorV1 {
    pub format_version: u16,
    pub compressed_size: u64,
    pub decoded_size: u64,
    pub sha256: [u8; 32],
}

impl SnapshotDescriptorV1 {
    /// Validate protocol version and both declared sizes.
    ///
    /// # Errors
    ///
    /// Returns [`SnapshotCodecError`] when the descriptor is empty, uses an
    /// unsupported version, or exceeds a protocol V1 size limit.
    pub fn validate(self) -> Result<(), SnapshotCodecError> {
        self.validate_with_limits(CodecLimits::PROTOCOL)
    }

    /// Return the exact number of 64 KiB chunks required by this descriptor.
    ///
    /// # Errors
    ///
    /// Returns [`SnapshotCodecError`] when the descriptor is invalid.
    pub fn total_chunks(self) -> Result<u32, SnapshotCodecError> {
        self.validate()?;
        total_chunks_for_size(self.compressed_size)
    }

    fn validate_with_limits(self, limits: CodecLimits) -> Result<(), SnapshotCodecError> {
        if self.format_version != SNAPSHOT_FORMAT_VERSION {
            return Err(SnapshotCodecError::UnsupportedVersion);
        }
        if self.compressed_size == 0 || self.decoded_size == 0 {
            return Err(SnapshotCodecError::EmptySnapshot);
        }
        if self.compressed_size > limits.max_compressed {
            return Err(SnapshotCodecError::CompressedTooLarge);
        }
        if self.decoded_size > limits.max_decoded {
            return Err(SnapshotCodecError::DecodedTooLarge);
        }
        Ok(())
    }
}

/// Validated, compressed snapshot bytes and their integrity descriptor.
#[derive(Clone, PartialEq, Eq)]
pub struct EncodedSnapshotV1 {
    descriptor: SnapshotDescriptorV1,
    compressed: Vec<u8>,
}

impl EncodedSnapshotV1 {
    #[must_use]
    pub const fn descriptor(&self) -> SnapshotDescriptorV1 {
        self.descriptor
    }

    #[must_use]
    pub fn compressed_bytes(&self) -> &[u8] {
        &self.compressed
    }

    #[must_use]
    pub fn chunks(&self) -> SnapshotChunks<'_> {
        SnapshotChunks::new(&self.compressed)
    }

    #[must_use]
    pub fn into_compressed_bytes(mut self) -> Vec<u8> {
        mem::take(&mut self.compressed)
    }
}

impl fmt::Debug for EncodedSnapshotV1 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EncodedSnapshotV1")
            .field("descriptor", &self.descriptor)
            .field("compressed", &"<redacted>")
            .finish()
    }
}

impl Drop for EncodedSnapshotV1 {
    fn drop(&mut self) {
        self.compressed.zeroize();
    }
}

/// One borrowed compressed-snapshot chunk.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct SnapshotChunkRef<'a> {
    pub index: u32,
    pub bytes: &'a [u8],
}

impl fmt::Debug for SnapshotChunkRef<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SnapshotChunkRef")
            .field("index", &self.index)
            .field("bytes_len", &self.bytes.len())
            .finish()
    }
}

/// Exact-size iterator over zero-based 64 KiB snapshot chunks.
#[derive(Clone)]
pub struct SnapshotChunks<'a> {
    inner: slice::Chunks<'a, u8>,
    next_index: u32,
}

impl<'a> SnapshotChunks<'a> {
    fn new(compressed: &'a [u8]) -> Self {
        Self {
            inner: compressed.chunks(SNAPSHOT_CHUNK_BYTES),
            next_index: 0,
        }
    }
}

impl<'a> Iterator for SnapshotChunks<'a> {
    type Item = SnapshotChunkRef<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        let bytes = self.inner.next()?;
        let index = self.next_index;
        self.next_index += 1;
        Some(SnapshotChunkRef { index, bytes })
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.inner.size_hint()
    }
}

impl ExactSizeIterator for SnapshotChunks<'_> {}

impl fmt::Debug for SnapshotChunks<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SnapshotChunks")
            .field("next_index", &self.next_index)
            .field("remaining_chunks", &self.inner.len())
            .finish()
    }
}

/// Strict in-order reassembler for one compressed snapshot.
pub struct SnapshotReassemblerV1 {
    declared_size: usize,
    total_chunks: u32,
    next_index: u32,
    compressed: Vec<u8>,
}

impl SnapshotReassemblerV1 {
    /// Allocate a bounded reassembly buffer after validating the descriptor.
    ///
    /// # Errors
    ///
    /// Returns [`SnapshotCodecError`] when the descriptor is invalid or the
    /// announced chunk count is not exactly implied by its compressed size.
    pub fn new(
        descriptor: SnapshotDescriptorV1,
        total_chunks: u32,
    ) -> Result<Self, SnapshotCodecError> {
        descriptor.validate()?;
        if total_chunks != descriptor.total_chunks()? {
            return Err(SnapshotCodecError::InvalidChunkCount);
        }
        let declared_size = usize::try_from(descriptor.compressed_size)
            .map_err(|_| SnapshotCodecError::CompressedTooLarge)?;
        Ok(Self {
            declared_size,
            total_chunks,
            next_index: 0,
            compressed: Vec::with_capacity(declared_size),
        })
    }

    #[must_use]
    pub const fn next_index(&self) -> u32 {
        self.next_index
    }

    /// Append the next exact chunk without accepting gaps or short chunks.
    ///
    /// # Errors
    ///
    /// Returns [`SnapshotCodecError`] for an out-of-order index, extra chunk,
    /// or a chunk whose length does not match its position.
    pub fn push(&mut self, index: u32, bytes: &[u8]) -> Result<(), SnapshotCodecError> {
        if index != self.next_index {
            return Err(SnapshotCodecError::ChunkOutOfOrder);
        }
        if index >= self.total_chunks {
            return Err(SnapshotCodecError::InvalidChunkCount);
        }

        let remaining = self
            .declared_size
            .checked_sub(self.compressed.len())
            .ok_or(SnapshotCodecError::InvalidChunkSize)?;
        let expected = if index + 1 == self.total_chunks {
            remaining
        } else {
            SNAPSHOT_CHUNK_BYTES
        };
        if bytes.len() != expected || bytes.is_empty() {
            return Err(SnapshotCodecError::InvalidChunkSize);
        }

        self.compressed.extend_from_slice(bytes);
        self.next_index += 1;
        Ok(())
    }

    /// Finish only after every exact byte has arrived.
    ///
    /// # Errors
    ///
    /// Returns [`SnapshotCodecError::IncompleteChunks`] when data is missing.
    pub fn finish(mut self) -> Result<Vec<u8>, SnapshotCodecError> {
        if self.next_index != self.total_chunks || self.compressed.len() != self.declared_size {
            return Err(SnapshotCodecError::IncompleteChunks);
        }
        Ok(mem::take(&mut self.compressed))
    }
}

impl fmt::Debug for SnapshotReassemblerV1 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SnapshotReassemblerV1")
            .field("declared_size", &self.declared_size)
            .field("total_chunks", &self.total_chunks)
            .field("next_index", &self.next_index)
            .field("received_bytes", &self.compressed.len())
            .finish()
    }
}

impl Drop for SnapshotReassemblerV1 {
    fn drop(&mut self) {
        self.compressed.zeroize();
    }
}

/// Snapshot validation, codec, integrity, or chunk-framing failure.
#[derive(Debug)]
pub enum SnapshotCodecError {
    UnsupportedVersion,
    EmptySnapshot,
    CompressedTooLarge,
    DecodedTooLarge,
    CompressedSizeMismatch,
    DecodedSizeMismatch,
    IntegrityMismatch,
    TrailingCompressedData,
    TrailingDecodedData,
    InvalidChunkCount,
    ChunkOutOfOrder,
    InvalidChunkSize,
    IncompleteChunks,
    Snapshot(SnapshotValidationError),
    Encode(postcard::Error),
    Decode(postcard::Error),
    Compression(io::Error),
    Decompression(io::Error),
}

impl fmt::Display for SnapshotCodecError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedVersion => f.write_str("snapshot codec version is unsupported"),
            Self::EmptySnapshot => f.write_str("snapshot descriptor contains an empty size"),
            Self::CompressedTooLarge => f.write_str("compressed snapshot exceeds its size limit"),
            Self::DecodedTooLarge => f.write_str("decoded snapshot exceeds its size limit"),
            Self::CompressedSizeMismatch => {
                f.write_str("compressed snapshot size does not match its descriptor")
            }
            Self::DecodedSizeMismatch => {
                f.write_str("decoded snapshot size does not match its descriptor")
            }
            Self::IntegrityMismatch => f.write_str("compressed snapshot SHA-256 does not match"),
            Self::TrailingCompressedData => {
                f.write_str("compressed snapshot contains trailing data")
            }
            Self::TrailingDecodedData => f.write_str("snapshot postcard contains trailing data"),
            Self::InvalidChunkCount => f.write_str("snapshot chunk count is invalid"),
            Self::ChunkOutOfOrder => f.write_str("snapshot chunk arrived out of order"),
            Self::InvalidChunkSize => f.write_str("snapshot chunk size is invalid"),
            Self::IncompleteChunks => f.write_str("snapshot chunks are incomplete"),
            Self::Snapshot(error) => write!(f, "{error}"),
            Self::Encode(_) => f.write_str("terminal snapshot could not be encoded"),
            Self::Decode(_) => f.write_str("terminal snapshot postcard is invalid"),
            Self::Compression(_) => f.write_str("terminal snapshot compression failed"),
            Self::Decompression(_) => f.write_str("terminal snapshot decompression failed"),
        }
    }
}

impl StdError for SnapshotCodecError {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        match self {
            Self::Snapshot(error) => Some(error),
            Self::Encode(error) | Self::Decode(error) => Some(error),
            Self::Compression(error) | Self::Decompression(error) => Some(error),
            Self::UnsupportedVersion
            | Self::EmptySnapshot
            | Self::CompressedTooLarge
            | Self::DecodedTooLarge
            | Self::CompressedSizeMismatch
            | Self::DecodedSizeMismatch
            | Self::IntegrityMismatch
            | Self::TrailingCompressedData
            | Self::TrailingDecodedData
            | Self::InvalidChunkCount
            | Self::ChunkOutOfOrder
            | Self::InvalidChunkSize
            | Self::IncompleteChunks => None,
        }
    }
}

impl From<SnapshotValidationError> for SnapshotCodecError {
    fn from(value: SnapshotValidationError) -> Self {
        Self::Snapshot(value)
    }
}

/// Validate, serialize, compress, and hash one terminal bootstrap.
///
/// # Errors
///
/// Returns [`SnapshotCodecError`] for invalid terminal state, postcard or zlib
/// failure, or either size limit.
pub fn encode_snapshot(
    snapshot: &TerminalBootstrapV1,
) -> Result<EncodedSnapshotV1, SnapshotCodecError> {
    snapshot.validate()?;
    let serialized_size =
        postcard::experimental::serialized_size(snapshot).map_err(SnapshotCodecError::Encode)?;
    if size_exceeds_limit(serialized_size, SNAPSHOT_MAX_DECODED_BYTES) {
        return Err(SnapshotCodecError::DecodedTooLarge);
    }

    let serialized =
        Zeroizing::new(postcard::to_stdvec(snapshot).map_err(SnapshotCodecError::Encode)?);
    if serialized.len() != serialized_size {
        return Err(SnapshotCodecError::DecodedSizeMismatch);
    }
    let decoded_size =
        u64::try_from(serialized.len()).map_err(|_| SnapshotCodecError::DecodedTooLarge)?;

    let mut compressed = compress_bounded(&serialized)?;
    let Ok(compressed_size) = u64::try_from(compressed.len()) else {
        compressed.zeroize();
        return Err(SnapshotCodecError::CompressedTooLarge);
    };
    let descriptor = SnapshotDescriptorV1 {
        format_version: SNAPSHOT_FORMAT_VERSION,
        compressed_size,
        decoded_size,
        sha256: sha256(&compressed),
    };
    let encoded = EncodedSnapshotV1 {
        descriptor,
        compressed,
    };
    encoded.descriptor.validate()?;
    Ok(encoded)
}

/// Verify and decode one complete compressed terminal bootstrap.
///
/// Descriptor sizes and SHA-256 are checked before postcard decoding. Zlib is
/// streamed through a fixed scratch buffer and stops at the declared size.
///
/// # Errors
///
/// Returns [`SnapshotCodecError`] for invalid metadata, integrity, compression,
/// postcard, or terminal state.
pub fn decode_snapshot(
    compressed: &[u8],
    descriptor: SnapshotDescriptorV1,
) -> Result<TerminalBootstrapV1, SnapshotCodecError> {
    decode_snapshot_with_limits(compressed, descriptor, CodecLimits::PROTOCOL)
}

/// Split externally received compressed bytes only after checking V1 bounds.
///
/// # Errors
///
/// Returns [`SnapshotCodecError`] when the byte slice is empty or oversized.
pub fn snapshot_chunks(compressed: &[u8]) -> Result<SnapshotChunks<'_>, SnapshotCodecError> {
    if compressed.is_empty() {
        return Err(SnapshotCodecError::EmptySnapshot);
    }
    if size_exceeds_limit(compressed.len(), SNAPSHOT_MAX_COMPRESSED_BYTES) {
        return Err(SnapshotCodecError::CompressedTooLarge);
    }
    Ok(SnapshotChunks::new(compressed))
}

#[derive(Debug, Clone, Copy)]
struct CodecLimits {
    max_compressed: u64,
    max_decoded: u64,
}

impl CodecLimits {
    const PROTOCOL: Self = Self {
        max_compressed: SNAPSHOT_MAX_COMPRESSED_BYTES,
        max_decoded: SNAPSHOT_MAX_DECODED_BYTES,
    };
}

#[derive(Debug)]
struct CappedWriter {
    bytes: Vec<u8>,
    limit: usize,
}

impl CappedWriter {
    fn new(limit: usize, input_size: usize) -> Self {
        Self {
            bytes: Vec::with_capacity(input_size.min(COMPRESSION_BUFFER_BYTES)),
            limit,
        }
    }

    fn into_bytes(mut self) -> Vec<u8> {
        mem::take(&mut self.bytes)
    }
}

impl Write for CappedWriter {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        let Some(next_len) = self.bytes.len().checked_add(buffer.len()) else {
            return Err(compressed_limit_error());
        };
        if next_len > self.limit {
            return Err(compressed_limit_error());
        }
        self.bytes.extend_from_slice(buffer);
        Ok(buffer.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Drop for CappedWriter {
    fn drop(&mut self) {
        self.bytes.zeroize();
    }
}

fn compress_bounded(serialized: &[u8]) -> Result<Vec<u8>, SnapshotCodecError> {
    let limit = usize::try_from(SNAPSHOT_MAX_COMPRESSED_BYTES)
        .map_err(|_| SnapshotCodecError::CompressedTooLarge)?;
    let writer = CappedWriter::new(limit, serialized.len());
    let mut zlib = ZlibEncoder::new(writer, Compression::default());
    zlib.write_all(serialized).map_err(map_compression_error)?;
    let writer = zlib.finish().map_err(map_compression_error)?;
    Ok(writer.into_bytes())
}

fn decode_snapshot_with_limits(
    compressed: &[u8],
    descriptor: SnapshotDescriptorV1,
    limits: CodecLimits,
) -> Result<TerminalBootstrapV1, SnapshotCodecError> {
    descriptor.validate_with_limits(limits)?;
    let compressed_len =
        u64::try_from(compressed.len()).map_err(|_| SnapshotCodecError::CompressedTooLarge)?;
    if compressed_len > limits.max_compressed {
        return Err(SnapshotCodecError::CompressedTooLarge);
    }
    if compressed_len != descriptor.compressed_size {
        return Err(SnapshotCodecError::CompressedSizeMismatch);
    }
    if sha256(compressed) != descriptor.sha256 {
        return Err(SnapshotCodecError::IntegrityMismatch);
    }

    let (decoded, consumed) = decompress_bounded(compressed, descriptor, limits)?;
    let decoded_len =
        u64::try_from(decoded.len()).map_err(|_| SnapshotCodecError::DecodedTooLarge)?;
    if decoded_len != descriptor.decoded_size {
        return Err(SnapshotCodecError::DecodedSizeMismatch);
    }
    if consumed != compressed_len {
        return Err(SnapshotCodecError::TrailingCompressedData);
    }

    let (snapshot, trailing) = postcard::take_from_bytes::<TerminalBootstrapV1>(&decoded)
        .map_err(SnapshotCodecError::Decode)?;
    if !trailing.is_empty() {
        return Err(SnapshotCodecError::TrailingDecodedData);
    }
    snapshot.validate()?;
    Ok(snapshot)
}

fn decompress_bounded(
    compressed: &[u8],
    descriptor: SnapshotDescriptorV1,
    limits: CodecLimits,
) -> Result<(Zeroizing<Vec<u8>>, u64), SnapshotCodecError> {
    let initial_capacity = usize::try_from(descriptor.decoded_size)
        .map_err(|_| SnapshotCodecError::DecodedTooLarge)?
        .min(COMPRESSION_BUFFER_BYTES);
    let mut decoded = Zeroizing::new(Vec::with_capacity(initial_capacity));
    let mut output = Zeroizing::new(vec![0_u8; DECOMPRESSION_BUFFER_BYTES]);
    let mut decompressor = Decompress::new(true);
    let mut input_offset = 0_usize;

    loop {
        let input_before = decompressor.total_in();
        let output_before = decompressor.total_out();
        let flush = if input_offset == compressed.len() {
            FlushDecompress::Finish
        } else {
            FlushDecompress::None
        };
        let status = decompressor
            .decompress(&compressed[input_offset..], &mut output[..], flush)
            .map_err(|error| {
                SnapshotCodecError::Decompression(io::Error::new(io::ErrorKind::InvalidData, error))
            })?;
        let consumed = usize::try_from(decompressor.total_in() - input_before)
            .map_err(|_| SnapshotCodecError::CompressedTooLarge)?;
        let produced = usize::try_from(decompressor.total_out() - output_before)
            .map_err(|_| SnapshotCodecError::DecodedTooLarge)?;
        input_offset = input_offset
            .checked_add(consumed)
            .ok_or(SnapshotCodecError::CompressedTooLarge)?;

        let next_decoded_len = decoded
            .len()
            .checked_add(produced)
            .ok_or(SnapshotCodecError::DecodedTooLarge)?;
        let next_decoded_len =
            u64::try_from(next_decoded_len).map_err(|_| SnapshotCodecError::DecodedTooLarge)?;
        if next_decoded_len > descriptor.decoded_size {
            return if next_decoded_len > limits.max_decoded {
                Err(SnapshotCodecError::DecodedTooLarge)
            } else {
                Err(SnapshotCodecError::DecodedSizeMismatch)
            };
        }
        decoded.extend_from_slice(&output[..produced]);

        match status {
            Status::StreamEnd => return Ok((decoded, decompressor.total_in())),
            Status::Ok | Status::BufError if consumed != 0 || produced != 0 => {}
            Status::Ok | Status::BufError => {
                return Err(SnapshotCodecError::Decompression(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "zlib stream ended before StreamEnd",
                )));
            }
        }
    }
}

fn total_chunks_for_size(compressed_size: u64) -> Result<u32, SnapshotCodecError> {
    let chunk_bytes =
        u64::try_from(SNAPSHOT_CHUNK_BYTES).map_err(|_| SnapshotCodecError::InvalidChunkCount)?;
    let total = compressed_size.div_ceil(chunk_bytes);
    u32::try_from(total).map_err(|_| SnapshotCodecError::InvalidChunkCount)
}

fn size_exceeds_limit(size: usize, limit: u64) -> bool {
    u64::try_from(size).map_or(true, |size| size > limit)
}

fn sha256(bytes: &[u8]) -> [u8; 32] {
    let digest = Sha256::digest(bytes);
    let mut result = [0; 32];
    result.copy_from_slice(&digest);
    result
}

fn compressed_limit_error() -> io::Error {
    io::Error::new(
        io::ErrorKind::FileTooLarge,
        "compressed snapshot limit exceeded",
    )
}

fn map_compression_error(error: io::Error) -> SnapshotCodecError {
    if error.kind() == io::ErrorKind::FileTooLarge {
        SnapshotCodecError::CompressedTooLarge
    } else {
        SnapshotCodecError::Compression(error)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::{
        CodecLimits, SnapshotCodecError, SnapshotDescriptorV1, SnapshotReassemblerV1,
        decode_snapshot, decode_snapshot_with_limits, encode_snapshot, sha256, snapshot_chunks,
    };
    use crate::{
        SNAPSHOT_FORMAT_VERSION, SNAPSHOT_MAX_COMPRESSED_BYTES,
        snapshot::{TerminalBootstrapV1, tests::minimal_snapshot},
    };
    use flate2::{Compression, write::ZlibEncoder};
    use std::io::Write;

    // Guards V2 postcard field and enum ordering without coupling tests to
    // compressor output.
    const MINIMAL_POSTCARD_FIXTURE: &[u8] = &[
        2, 7, 2, 2, 4, 1, 32, 0, 0, 0, 0, 1, 1, 32, 0, 0, 0, 0, 1, 1, 32, 0, 0, 0, 0, 1, 1, 32, 0,
        0, 0, 0, 1, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 4, 1, 32, 0, 0, 0, 0,
        1, 1, 32, 0, 0, 0, 0, 1, 1, 32, 0, 0, 0, 0, 1, 1, 32, 0, 0, 0, 0, 1, 2, 0, 0, 0, 0, 0, 0,
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 144, 78, 0, 0, 1, 1, 0, 0, 0, 0, 0, 0,
        0, 0, 0, 1, 4, 0, 1, 0, 2, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    ];

    fn compress(bytes: &[u8]) -> Vec<u8> {
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(bytes).unwrap();
        encoder.finish().unwrap()
    }

    fn descriptor(compressed: &[u8], decoded_size: u64) -> SnapshotDescriptorV1 {
        SnapshotDescriptorV1 {
            format_version: SNAPSHOT_FORMAT_VERSION,
            compressed_size: u64::try_from(compressed.len()).unwrap(),
            decoded_size,
            sha256: sha256(compressed),
        }
    }

    #[test]
    fn snapshot_binary_codec_round_trips_fixture() {
        let expected = minimal_snapshot();
        let encoded = postcard::to_stdvec(&expected).unwrap();
        assert_eq!(encoded, MINIMAL_POSTCARD_FIXTURE);
        let (decoded, trailing) =
            postcard::take_from_bytes::<TerminalBootstrapV1>(&encoded).unwrap();
        assert!(trailing.is_empty());
        decoded.validate().unwrap();
        assert_eq!(decoded, expected);
    }

    #[test]
    fn compressed_snapshot_round_trips() {
        let expected = minimal_snapshot();
        let encoded = encode_snapshot(&expected).unwrap();
        let actual = decode_snapshot(encoded.compressed_bytes(), encoded.descriptor()).unwrap();
        assert_eq!(actual, expected);
    }

    #[test]
    fn compressed_limit_is_checked_before_decode() {
        let descriptor = SnapshotDescriptorV1 {
            format_version: SNAPSHOT_FORMAT_VERSION,
            compressed_size: SNAPSHOT_MAX_COMPRESSED_BYTES + 1,
            decoded_size: 1,
            sha256: [0; 32],
        };
        assert!(matches!(
            decode_snapshot(&[], descriptor),
            Err(SnapshotCodecError::CompressedTooLarge)
        ));
    }

    #[test]
    fn decoded_limit_stops_decompression_bomb() {
        let decoded = vec![0; 1025];
        let compressed = compress(&decoded);
        let descriptor = descriptor(&compressed, 1024);
        assert!(matches!(
            decode_snapshot_with_limits(
                &compressed,
                descriptor,
                CodecLimits {
                    max_compressed: 1024 * 1024,
                    max_decoded: 1024,
                }
            ),
            Err(SnapshotCodecError::DecodedTooLarge)
        ));
    }

    #[test]
    fn sha256_mismatch_is_rejected() {
        let encoded = encode_snapshot(&minimal_snapshot()).unwrap();
        let mut descriptor = encoded.descriptor();
        descriptor.sha256[0] ^= 1;
        assert!(matches!(
            decode_snapshot(encoded.compressed_bytes(), descriptor),
            Err(SnapshotCodecError::IntegrityMismatch)
        ));
    }

    #[test]
    fn declared_compressed_or_decoded_size_mismatch_is_rejected() {
        let encoded = encode_snapshot(&minimal_snapshot()).unwrap();

        let mut compressed_mismatch = encoded.descriptor();
        compressed_mismatch.compressed_size += 1;
        assert!(matches!(
            decode_snapshot(encoded.compressed_bytes(), compressed_mismatch),
            Err(SnapshotCodecError::CompressedSizeMismatch)
        ));

        let mut decoded_mismatch = encoded.descriptor();
        decoded_mismatch.decoded_size += 1;
        assert!(matches!(
            decode_snapshot(encoded.compressed_bytes(), decoded_mismatch),
            Err(SnapshotCodecError::DecodedSizeMismatch)
        ));
    }

    #[test]
    fn truncated_or_trailing_data_is_rejected() {
        let encoded = encode_snapshot(&minimal_snapshot()).unwrap();

        let truncated = &encoded.compressed_bytes()[..encoded.compressed_bytes().len() - 1];
        let truncated_descriptor = descriptor(truncated, encoded.descriptor().decoded_size);
        assert!(decode_snapshot(truncated, truncated_descriptor).is_err());

        let mut trailing_compressed = encoded.compressed_bytes().to_vec();
        trailing_compressed.push(0);
        let trailing_descriptor =
            descriptor(&trailing_compressed, encoded.descriptor().decoded_size);
        assert!(matches!(
            decode_snapshot(&trailing_compressed, trailing_descriptor),
            Err(SnapshotCodecError::TrailingCompressedData)
        ));

        let mut trailing_postcard = postcard::to_stdvec(&minimal_snapshot()).unwrap();
        trailing_postcard.push(0);
        let compressed = compress(&trailing_postcard);
        let descriptor = descriptor(&compressed, u64::try_from(trailing_postcard.len()).unwrap());
        assert!(matches!(
            decode_snapshot(&compressed, descriptor),
            Err(SnapshotCodecError::TrailingDecodedData)
        ));
    }

    #[test]
    fn chunking_reassembles_exact_compressed_bytes() {
        let compressed: Vec<_> = (0..crate::SNAPSHOT_CHUNK_BYTES * 2 + 17)
            .map(|index| u8::try_from(index % 251).unwrap())
            .collect();
        let descriptor = descriptor(&compressed, 1);
        let chunks: Vec<_> = snapshot_chunks(&compressed).unwrap().collect();
        assert_eq!(
            format!("{:?}", chunks[0]),
            "SnapshotChunkRef { index: 0, bytes_len: 65536 }"
        );
        assert_eq!(
            u32::try_from(chunks.len()).unwrap(),
            descriptor.total_chunks().unwrap()
        );

        let mut reassembler =
            SnapshotReassemblerV1::new(descriptor, descriptor.total_chunks().unwrap()).unwrap();
        for chunk in chunks {
            reassembler.push(chunk.index, chunk.bytes).unwrap();
        }
        assert_eq!(reassembler.finish().unwrap(), compressed);
    }

    #[test]
    fn reassembler_rejects_untrusted_counts_order_and_sizes() {
        let encoded = encode_snapshot(&minimal_snapshot()).unwrap();
        let descriptor = encoded.descriptor();
        let total_chunks = descriptor.total_chunks().unwrap();

        assert!(matches!(
            SnapshotReassemblerV1::new(descriptor, total_chunks + 1),
            Err(SnapshotCodecError::InvalidChunkCount)
        ));

        let mut reassembler = SnapshotReassemblerV1::new(descriptor, total_chunks).unwrap();
        assert!(matches!(
            reassembler.push(1, encoded.compressed_bytes()),
            Err(SnapshotCodecError::ChunkOutOfOrder)
        ));
        assert!(matches!(
            reassembler.push(0, &encoded.compressed_bytes()[..1]),
            Err(SnapshotCodecError::InvalidChunkSize)
        ));
        assert!(matches!(
            reassembler.finish(),
            Err(SnapshotCodecError::IncompleteChunks)
        ));
    }
}
