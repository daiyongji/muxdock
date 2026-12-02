//! Live Share terminal output as one raw DEFLATE stream per room (ADR-0257).
//!
//! The host keeps one [`OutputEncoderV1`] for a shared session and every
//! receiver keeps one [`OutputDecoderV1`]. Each frame ends with a sync flush,
//! so it decodes completely on arrival. A frame marked `reset` starts a fresh
//! compressor on the host and a fresh decompressor on every receiver; a joiner
//! starts decoding at the first reset frame after its snapshot.

use crate::BULK_CHUNK_MAX_BYTES;
use flate2::{Compress, Compression, Decompress, FlushCompress, FlushDecompress, Status};
use std::{error::Error as StdError, fmt};

/// DEFLATE level used for terminal output.
pub const OUTPUT_COMPRESSION_LEVEL: u32 = 6;

/// One compressed terminal-output frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncodedOutputV1 {
    /// The host started a fresh compressor for this frame.
    pub reset: bool,
    /// Length of the terminal output this frame decodes to.
    pub decoded_len: u32,
    /// Raw DEFLATE bytes ending in a sync flush.
    pub bytes: Vec<u8>,
}

/// Failure to compress or decompress terminal output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputCodecError {
    /// A frame carried no output.
    Empty,
    /// The decoded or compressed frame exceeds `BULK_CHUNK_MAX_BYTES`.
    TooLarge,
    /// The compressor failed or stopped making progress.
    Compress,
    /// The bytes are not a valid continuation of the stream.
    Decompress,
    /// A receiver got a frame before the first reset frame of its stream.
    MissingReset,
    /// The frame decoded to a length other than its declared `decoded_len`.
    LengthMismatch,
}

impl fmt::Display for OutputCodecError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Empty => "terminal output frame is empty",
            Self::TooLarge => "terminal output frame exceeds the protocol limit",
            Self::Compress => "terminal output compression failed",
            Self::Decompress => "terminal output stream is corrupt",
            Self::MissingReset => "terminal output stream did not start at a reset frame",
            Self::LengthMismatch => "terminal output frame decoded to the wrong length",
        })
    }
}

impl StdError for OutputCodecError {}

/// Host side of the output stream.
pub struct OutputEncoderV1 {
    compress: Compress,
    restart: bool,
    frames: u64,
    decoded_bytes: u64,
    encoded_bytes: u64,
}

impl Default for OutputEncoderV1 {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for OutputEncoderV1 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OutputEncoderV1")
            .field("restart", &self.restart)
            .field("frames", &self.frames)
            .field("decoded_bytes", &self.decoded_bytes)
            .field("encoded_bytes", &self.encoded_bytes)
            .finish_non_exhaustive()
    }
}

impl OutputEncoderV1 {
    /// A new stream. Its first frame is a reset frame.
    #[must_use]
    pub fn new() -> Self {
        Self {
            compress: new_compressor(),
            restart: true,
            frames: 0,
            decoded_bytes: 0,
            encoded_bytes: 0,
        }
    }

    /// Make the next frame a reset frame, for example after the host resumed
    /// on a new socket and frames may have been dropped.
    pub fn restart(&mut self) {
        self.restart = true;
    }

    /// Compress one output chunk. `reset` asks for a reset frame; the first
    /// frame and the first after [`Self::restart`] are reset frames anyway.
    ///
    /// # Errors
    ///
    /// Returns [`OutputCodecError`] for an empty or oversized chunk or a
    /// compressor failure. After an error the next frame is a reset frame.
    pub fn encode(
        &mut self,
        bytes: &[u8],
        reset: bool,
    ) -> Result<EncodedOutputV1, OutputCodecError> {
        if bytes.is_empty() {
            self.restart = true;
            return Err(OutputCodecError::Empty);
        }
        let Some(decoded_len) = u32::try_from(bytes.len())
            .ok()
            .filter(|_| bytes.len() <= BULK_CHUNK_MAX_BYTES)
        else {
            self.restart = true;
            return Err(OutputCodecError::TooLarge);
        };
        let reset = reset || self.restart;
        if reset {
            self.compress = new_compressor();
        }
        let encoded = match deflate_sync(&mut self.compress, bytes) {
            Ok(encoded) if encoded.len() <= BULK_CHUNK_MAX_BYTES => encoded,
            Ok(_) => {
                self.restart = true;
                return Err(OutputCodecError::TooLarge);
            }
            Err(error) => {
                self.restart = true;
                return Err(error);
            }
        };
        self.restart = false;
        self.frames = self.frames.saturating_add(1);
        self.decoded_bytes = self.decoded_bytes.saturating_add(u64::from(decoded_len));
        self.encoded_bytes = self
            .encoded_bytes
            .saturating_add(u64::try_from(encoded.len()).unwrap_or(u64::MAX));
        Ok(EncodedOutputV1 {
            reset,
            decoded_len,
            bytes: encoded,
        })
    }

    /// Frames encoded so far.
    #[must_use]
    pub const fn frames(&self) -> u64 {
        self.frames
    }

    /// Terminal-output bytes encoded so far.
    #[must_use]
    pub const fn decoded_bytes(&self) -> u64 {
        self.decoded_bytes
    }

    /// Compressed bytes produced so far.
    #[must_use]
    pub const fn encoded_bytes(&self) -> u64 {
        self.encoded_bytes
    }
}

/// Receiver side of the output stream.
#[derive(Default)]
pub struct OutputDecoderV1 {
    decompress: Option<Decompress>,
}

impl fmt::Debug for OutputDecoderV1 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OutputDecoderV1")
            .field("awaiting_reset", &self.decompress.is_none())
            .finish()
    }
}

impl OutputDecoderV1 {
    /// A decoder that accepts only a reset frame next, as after a snapshot.
    #[must_use]
    pub const fn awaiting_reset() -> Self {
        Self { decompress: None }
    }

    /// Whether the next frame must be a reset frame.
    #[must_use]
    pub const fn is_awaiting_reset(&self) -> bool {
        self.decompress.is_none()
    }

    /// Decode one frame into exactly `decoded_len` bytes of terminal output.
    ///
    /// # Errors
    ///
    /// Returns [`OutputCodecError`] when the stream has not started at a reset
    /// frame, the bytes do not inflate, or they inflate to another length.
    /// After an error the decoder waits for the next reset frame.
    pub fn decode(
        &mut self,
        reset: bool,
        decoded_len: u32,
        bytes: &[u8],
    ) -> Result<Vec<u8>, OutputCodecError> {
        if reset {
            self.decompress = Some(Decompress::new(false));
        }
        let Some(decompress) = self.decompress.as_mut() else {
            return Err(OutputCodecError::MissingReset);
        };
        let result = inflate_exact(decompress, decoded_len, bytes);
        if result.is_err() {
            self.decompress = None;
        }
        result
    }
}

fn new_compressor() -> Compress {
    Compress::new(Compression::new(OUTPUT_COMPRESSION_LEVEL), false)
}

fn consumed_since(total: u64, start: u64) -> Result<usize, OutputCodecError> {
    usize::try_from(total.saturating_sub(start)).map_err(|_| OutputCodecError::TooLarge)
}

fn deflate_sync(compress: &mut Compress, input: &[u8]) -> Result<Vec<u8>, OutputCodecError> {
    let start = compress.total_in();
    let mut out = Vec::with_capacity(input.len() + input.len() / 8 + 64);
    loop {
        let consumed = consumed_since(compress.total_in(), start)?;
        let remaining = input.get(consumed..).ok_or(OutputCodecError::Compress)?;
        if out.len() == out.capacity() {
            out.reserve(1024);
        }
        let progress = (compress.total_in(), compress.total_out());
        compress
            .compress_vec(remaining, &mut out, FlushCompress::Sync)
            .map_err(|_| OutputCodecError::Compress)?;
        let consumed = consumed_since(compress.total_in(), start)?;
        // A sync flush is complete once all input is in and the output still
        // had room: deflate stops early only when the output is full.
        if consumed == input.len() && out.len() < out.capacity() {
            return Ok(out);
        }
        if (compress.total_in(), compress.total_out()) == progress && out.len() < out.capacity() {
            return Err(OutputCodecError::Compress);
        }
        if out.len() > BULK_CHUNK_MAX_BYTES.saturating_mul(2) {
            return Err(OutputCodecError::TooLarge);
        }
    }
}

fn inflate_exact(
    decompress: &mut Decompress,
    decoded_len: u32,
    input: &[u8],
) -> Result<Vec<u8>, OutputCodecError> {
    let expected = usize::try_from(decoded_len).map_err(|_| OutputCodecError::TooLarge)?;
    if expected == 0 || input.is_empty() {
        return Err(OutputCodecError::Empty);
    }
    if expected > BULK_CHUNK_MAX_BYTES || input.len() > BULK_CHUNK_MAX_BYTES {
        return Err(OutputCodecError::TooLarge);
    }
    // One spare byte: a stream that would produce more than declared fills it
    // and is rejected, and the trailing sync marker still has room to finish.
    let mut out = Vec::with_capacity(expected + 1);
    let start = decompress.total_in();
    loop {
        let consumed = consumed_since(decompress.total_in(), start)?;
        let remaining = input.get(consumed..).ok_or(OutputCodecError::Decompress)?;
        let progress = (decompress.total_in(), decompress.total_out());
        let status = decompress
            .decompress_vec(remaining, &mut out, FlushDecompress::Sync)
            .map_err(|_| OutputCodecError::Decompress)?;
        if status == Status::StreamEnd {
            // The host never finishes its stream.
            return Err(OutputCodecError::Decompress);
        }
        if out.len() > expected {
            return Err(OutputCodecError::LengthMismatch);
        }
        if consumed_since(decompress.total_in(), start)? == input.len() {
            break;
        }
        if (decompress.total_in(), decompress.total_out()) == progress {
            return Err(OutputCodecError::Decompress);
        }
    }
    if out.len() == expected {
        Ok(out)
    } else {
        Err(OutputCodecError::LengthMismatch)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    fn decode_all(decoder: &mut OutputDecoderV1, frames: &[EncodedOutputV1]) -> Vec<u8> {
        frames
            .iter()
            .flat_map(|frame| {
                decoder
                    .decode(frame.reset, frame.decoded_len, &frame.bytes)
                    .unwrap()
            })
            .collect()
    }

    fn sample_chunks() -> Vec<Vec<u8>> {
        let mut chunks = Vec::new();
        for i in 0..200_u32 {
            chunks.push(
                format!("\x1b[38;5;246m✻ Working… ({i}s · esc to interrupt)\x1b[39m\r")
                    .into_bytes(),
            );
            if i % 17 == 0 {
                chunks.push(
                    format!("\x1b[2K● Read docs/file-{i}.md\r\n  ⎿ Read {i} lines\r\n")
                        .repeat(40)
                        .into_bytes(),
                );
            }
        }
        chunks
    }

    #[test]
    fn a_stream_of_frames_round_trips_and_compresses() {
        let chunks = sample_chunks();
        let mut encoder = OutputEncoderV1::new();
        let frames: Vec<_> = chunks
            .iter()
            .map(|chunk| encoder.encode(chunk, false).unwrap())
            .collect();
        assert!(frames[0].reset);
        assert!(frames[1..].iter().all(|frame| !frame.reset));

        let mut decoder = OutputDecoderV1::awaiting_reset();
        assert_eq!(decode_all(&mut decoder, &frames), chunks.concat());

        let raw: usize = chunks.iter().map(Vec::len).sum();
        let compressed: usize = frames.iter().map(|frame| frame.bytes.len()).sum();
        assert!(compressed * 4 < raw, "{compressed} of {raw} bytes");
        assert_eq!(encoder.frames(), u64::try_from(frames.len()).unwrap());
        assert_eq!(encoder.decoded_bytes(), u64::try_from(raw).unwrap());
        assert_eq!(encoder.encoded_bytes(), u64::try_from(compressed).unwrap());
    }

    #[test]
    fn incompressible_output_stays_within_the_frame_limit() {
        let mut state = 0x2545_f491_u32;
        let noise: Vec<u8> = (0..BULK_CHUNK_MAX_BYTES - 64)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                state.to_le_bytes()[0]
            })
            .collect();
        let mut encoder = OutputEncoderV1::new();
        let first = encoder.encode(&noise[..4096], false).unwrap();
        let large = encoder.encode(&noise, false).unwrap();
        assert!(large.bytes.len() <= BULK_CHUNK_MAX_BYTES);
        let mut decoder = OutputDecoderV1::awaiting_reset();
        assert_eq!(
            decode_all(&mut decoder, &[first, large]),
            [&noise[..4096], &noise[..]].concat()
        );
    }

    #[test]
    fn a_reset_frame_lets_a_new_receiver_join_mid_stream() {
        let chunks = sample_chunks();
        let (before, after) = chunks.split_at(chunks.len() / 2);
        let mut encoder = OutputEncoderV1::new();
        let early: Vec<_> = before
            .iter()
            .map(|chunk| encoder.encode(chunk, false).unwrap())
            .collect();
        let late: Vec<_> = after
            .iter()
            .enumerate()
            .map(|(index, chunk)| encoder.encode(chunk, index == 0).unwrap())
            .collect();
        assert!(late[0].reset);

        // A receiver that has read the whole stream restarts at the reset.
        let mut existing = OutputDecoderV1::awaiting_reset();
        let mut all = early;
        all.extend(late.iter().cloned());
        assert_eq!(decode_all(&mut existing, &all), chunks.concat());

        // A joiner whose snapshot ends before the reset starts there.
        let mut joiner = OutputDecoderV1::awaiting_reset();
        assert_eq!(decode_all(&mut joiner, &late), after.concat());
    }

    #[test]
    fn a_joiner_rejects_a_first_frame_without_reset() {
        let mut encoder = OutputEncoderV1::new();
        let first = encoder.encode(b"first", false).unwrap();
        let second = encoder.encode(b"second", false).unwrap();
        let mut joiner = OutputDecoderV1::awaiting_reset();
        assert_eq!(
            joiner.decode(second.reset, second.decoded_len, &second.bytes),
            Err(OutputCodecError::MissingReset)
        );
        assert_eq!(
            joiner
                .decode(first.reset, first.decoded_len, &first.bytes)
                .unwrap(),
            b"first"
        );
    }

    #[test]
    fn a_wrong_decoded_len_is_rejected_and_waits_for_a_reset() {
        let mut encoder = OutputEncoderV1::new();
        let frame = encoder.encode(b"hello terminal", false).unwrap();
        for wrong in [frame.decoded_len - 1, frame.decoded_len + 1] {
            let mut decoder = OutputDecoderV1::awaiting_reset();
            assert_eq!(
                decoder.decode(true, wrong, &frame.bytes),
                Err(OutputCodecError::LengthMismatch)
            );
            assert!(decoder.is_awaiting_reset());
        }
        let mut decoder = OutputDecoderV1::awaiting_reset();
        let too_large = u32::try_from(BULK_CHUNK_MAX_BYTES + 1).unwrap();
        assert_eq!(
            decoder.decode(true, too_large, &frame.bytes),
            Err(OutputCodecError::TooLarge)
        );
    }

    #[test]
    fn a_frame_that_expands_beyond_its_declared_length_stops_at_the_limit() {
        let zeros = vec![0_u8; BULK_CHUNK_MAX_BYTES];
        let mut encoder = OutputEncoderV1::new();
        let frame = encoder.encode(&zeros, false).unwrap();
        assert!(frame.bytes.len() < 1024);
        let mut decoder = OutputDecoderV1::awaiting_reset();
        assert_eq!(
            decoder.decode(true, 16, &frame.bytes),
            Err(OutputCodecError::LengthMismatch)
        );
    }

    #[test]
    fn corrupt_bytes_are_rejected() {
        let mut decoder = OutputDecoderV1::awaiting_reset();
        assert!(decoder.decode(true, 8, &[0xff; 8]).is_err());
        assert!(decoder.is_awaiting_reset());
    }

    #[test]
    fn a_restarted_encoder_sends_a_reset_frame_next() {
        let mut encoder = OutputEncoderV1::new();
        assert!(encoder.encode(b"a", false).unwrap().reset);
        assert!(!encoder.encode(b"b", false).unwrap().reset);
        encoder.restart();
        assert!(encoder.encode(b"c", false).unwrap().reset);
        assert!(!encoder.encode(b"d", false).unwrap().reset);
        assert_eq!(encoder.encode(b"", false), Err(OutputCodecError::Empty));
        assert!(encoder.encode(b"e", false).unwrap().reset);
    }
}
