//! Bounded, transparent fragmentation of one already-encrypted Host frame.
//!
//! Fragmentation never changes AEAD: authenticate only the complete ciphertext
//! through `SecureChannel::open`. The relay forwards small frames without ever
//! allocating the complete bootstrap or learning terminal content.

use crate::{PLAINTEXT_MAX_BYTES, crypto::SealedFrame};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use std::{error::Error, fmt};

pub const CIPHERTEXT_CHUNK_MAX_BYTES: usize = 64 * 1024;
pub const CIPHERTEXT_MAX_ENCODED_BYTES: usize = (PLAINTEXT_MAX_BYTES + 16).div_ceil(3) * 4;
const MAX_SEQUENCE: u64 = 1 << 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameAssemblyError;
impl fmt::Display for FrameAssemblyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("invalid or out-of-order encrypted frame fragments")
    }
}
impl Error for FrameAssemblyError {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrameChunk {
    pub seq: u64,
    pub nonce: String,
    /// Encoded ASCII ciphertext length, including the encoded AEAD tag.
    pub total_len: u32,
    /// ASCII byte offset within the complete encoded ciphertext.
    pub offset: u32,
    pub chunk: String,
}

struct PartialFrame {
    seq: u64,
    nonce: String,
    total_len: usize,
    ciphertext: String,
}

/// At most one incomplete ciphertext. Invalid fragments discard its buffer.
#[derive(Default)]
pub struct BoundedFrameAssembler {
    partial: Option<PartialFrame>,
}

impl BoundedFrameAssembler {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
    #[must_use]
    pub fn is_pending(&self) -> bool {
        self.partial.is_some()
    }
    pub fn clear(&mut self) {
        self.partial = None;
    }

    /// Accept the next bounded fragment. No decryption occurs before completion.
    /// # Errors
    /// Rejects interleaving, overlaps, gaps, changing headers, invalid base64
    /// text and forged totals before growing the accumulation buffer.
    pub fn push(&mut self, chunk: FrameChunk) -> Result<Option<SealedFrame>, FrameAssemblyError> {
        let result = self.push_inner(chunk);
        if result.is_err() {
            self.clear();
        }
        result
    }

    fn push_inner(&mut self, chunk: FrameChunk) -> Result<Option<SealedFrame>, FrameAssemblyError> {
        let total = usize::try_from(chunk.total_len).map_err(|_| FrameAssemblyError)?;
        let offset = usize::try_from(chunk.offset).map_err(|_| FrameAssemblyError)?;
        validate_header(chunk.seq, &chunk.nonce, total)?;
        let end = offset
            .checked_add(chunk.chunk.len())
            .ok_or(FrameAssemblyError)?;
        if chunk.chunk.is_empty()
            || chunk.chunk.len() > CIPHERTEXT_CHUNK_MAX_BYTES
            || !offset.is_multiple_of(4)
            || !chunk.chunk.len().is_multiple_of(4)
            || end > total
            || !base64_text(&chunk.chunk, end == total)
        {
            return Err(FrameAssemblyError);
        }
        if let Some(pending) = self.partial.as_mut() {
            if pending.seq != chunk.seq
                || pending.nonce != chunk.nonce
                || pending.total_len != total
                || pending.ciphertext.len() != offset
            {
                return Err(FrameAssemblyError);
            }
            pending.ciphertext.push_str(&chunk.chunk);
        } else {
            if offset != 0 {
                return Err(FrameAssemblyError);
            }
            self.partial = Some(PartialFrame {
                seq: chunk.seq,
                nonce: chunk.nonce,
                total_len: total,
                // Never reserve a declared multi-megabyte total on the first fragment.
                ciphertext: chunk.chunk,
            });
        }
        if end != total {
            return Ok(None);
        }
        let pending = self.partial.take().ok_or(FrameAssemblyError)?;
        Ok(Some(SealedFrame {
            seq: pending.seq,
            nonce: pending.nonce,
            ciphertext: pending.ciphertext,
        }))
    }
}

/// Borrowed lazy splitter; only the current at-most-64-KiB piece is cloned.
pub struct FrameChunks<'a> {
    frame: &'a SealedFrame,
    offset: usize,
    total_len: u32,
}
impl Iterator for FrameChunks<'_> {
    type Item = FrameChunk;
    fn next(&mut self) -> Option<Self::Item> {
        if self.offset == self.frame.ciphertext.len() {
            return None;
        }
        let end = (self.offset + CIPHERTEXT_CHUNK_MAX_BYTES).min(self.frame.ciphertext.len());
        let offset = u32::try_from(self.offset).ok()?;
        let chunk = FrameChunk {
            seq: self.frame.seq,
            nonce: self.frame.nonce.clone(),
            total_len: self.total_len,
            offset,
            chunk: self.frame.ciphertext[self.offset..end].to_owned(),
        };
        self.offset = end;
        Some(chunk)
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        let remaining =
            (self.frame.ciphertext.len() - self.offset).div_ceil(CIPHERTEXT_CHUNK_MAX_BYTES);
        (remaining, Some(remaining))
    }
}
impl ExactSizeIterator for FrameChunks<'_> {}

/// Split a complete sealed frame without allocating a vector of its pieces.
/// # Errors
/// Rejects invalid header/base64 or ciphertext beyond the plaintext-derived bound.
pub fn split_frame(frame: &SealedFrame) -> Result<FrameChunks<'_>, FrameAssemblyError> {
    validate_header(frame.seq, &frame.nonce, frame.ciphertext.len())?;
    if !base64_text(&frame.ciphertext, true) {
        return Err(FrameAssemblyError);
    }
    Ok(FrameChunks {
        frame,
        offset: 0,
        total_len: u32::try_from(frame.ciphertext.len()).map_err(|_| FrameAssemblyError)?,
    })
}

fn validate_header(seq: u64, nonce: &str, total: usize) -> Result<(), FrameAssemblyError> {
    if seq >= MAX_SEQUENCE
        || !(24..=CIPHERTEXT_MAX_ENCODED_BYTES).contains(&total)
        || !total.is_multiple_of(4)
        || nonce.len() != 16
        || STANDARD
            .decode(nonce)
            .map_or(true, |bytes| bytes.len() != 12)
    {
        return Err(FrameAssemblyError);
    }
    Ok(())
}

fn base64_text(text: &str, final_piece: bool) -> bool {
    let bytes = text.as_bytes();
    let body = if final_piece {
        text.trim_end_matches('=')
    } else {
        text
    };
    bytes.len() - body.len() <= 2
        && body
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'+' || byte == b'/')
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::crypto::{ChannelContext, CryptoError, KeyPair, SecureChannel, random_secret};

    fn channels() -> (SecureChannel, SecureChannel) {
        let host = KeyPair::generate().unwrap();
        let peer = KeyPair::generate().unwrap();
        let context = ChannelContext {
            connection_id: random_secret().unwrap(),
            peer_nonce: random_secret().unwrap(),
            host_nonce: random_secret().unwrap(),
        };
        (
            SecureChannel::new_host(&host, &peer.public_key_hex(), &context).unwrap(),
            SecureChannel::new_peer(&peer, &host.public_key_hex(), &context).unwrap(),
        )
    }

    #[test]
    fn large_ciphertext_is_authenticated_only_after_complete_reassembly() {
        let (mut host, mut peer) = channels();
        let plaintext = vec![b'x'; 1024 * 1024];
        let frame = host.seal(&plaintext).unwrap();
        let mut assembler = BoundedFrameAssembler::new();
        let mut completed = None;
        for part in split_frame(&frame).unwrap() {
            assert!(part.chunk.len() <= CIPHERTEXT_CHUNK_MAX_BYTES);
            let final_piece =
                usize::try_from(part.offset).unwrap() + part.chunk.len() == frame.ciphertext.len();
            let result = assembler.push(part).unwrap();
            assert_eq!(result.is_some(), final_piece);
            if result.is_some() {
                completed = result;
            }
        }
        assert!(!assembler.is_pending());
        let completed = completed.unwrap();
        assert_eq!(completed, frame);
        assert_eq!(
            peer.open(&completed).unwrap().as_slice(),
            plaintext.as_slice()
        );
        assert_eq!(peer.open(&completed).unwrap_err(), CryptoError::Replay);
        // Reassembling an old complete frame must not bypass channel replay checks.
        for part in split_frame(&frame).unwrap() {
            if let Some(replayed) = assembler.push(part).unwrap() {
                assert_eq!(peer.open(&replayed).unwrap_err(), CryptoError::Replay);
            }
        }
    }

    #[test]
    fn ordering_headers_and_totals_are_checked_before_append_and_clear_on_failure() {
        let (mut host, _) = channels();
        let frame = host
            .seal(&vec![b'x'; CIPHERTEXT_CHUNK_MAX_BYTES * 2])
            .unwrap();
        let chunks: Vec<_> = split_frame(&frame).unwrap().collect();
        let mut assembler = BoundedFrameAssembler::new();
        assert!(assembler.push(chunks[1].clone()).is_err());
        for change in 0..6 {
            assert!(assembler.push(chunks[0].clone()).unwrap().is_none());
            let mut wrong = chunks[1].clone();
            match change {
                0 => wrong.offset = 0,
                1 => wrong.offset += 4,
                2 => wrong.seq += 1,
                3 => wrong.nonce = STANDARD.encode([1; 12]),
                4 => wrong.total_len += 4,
                _ => wrong.chunk.replace_range(0..1, "!"),
            }
            assert!(assembler.push(wrong).is_err());
            assert!(!assembler.is_pending());
        }
    }

    #[test]
    fn forged_sizes_and_unbounded_chunks_never_allocate_an_inflight_frame() {
        let (mut host, _) = channels();
        let frame = host.seal(b"small").unwrap();
        let first = split_frame(&frame).unwrap().next().unwrap();
        for change in 0..6 {
            let mut wrong = first.clone();
            match change {
                0 => wrong.total_len = u32::MAX,
                1 => wrong.total_len = 0,
                2 => wrong.total_len = 25,
                3 => wrong.chunk = "A".repeat(CIPHERTEXT_CHUNK_MAX_BYTES + 4),
                4 => wrong.nonce = "A".repeat(1_000_000),
                _ => wrong.offset = u32::MAX,
            }
            let mut assembler = BoundedFrameAssembler::new();
            assert!(assembler.push(wrong).is_err());
            assert!(!assembler.is_pending());
        }
    }

    #[test]
    fn tampered_complete_ciphertext_cannot_advance_channel_or_escape_fragment_bounds() {
        let (mut host, mut peer) = channels();
        let frame = host
            .seal(&vec![b'x'; CIPHERTEXT_CHUNK_MAX_BYTES * 2])
            .unwrap();
        let mut assembler = BoundedFrameAssembler::new();
        for mut part in split_frame(&frame).unwrap() {
            if part.offset == 0 {
                let changed = if part.chunk.starts_with('A') {
                    "B"
                } else {
                    "A"
                };
                part.chunk.replace_range(0..1, changed);
            }
            if let Some(tampered) = assembler.push(part).unwrap() {
                assert_eq!(
                    peer.open(&tampered).unwrap_err(),
                    CryptoError::Authentication
                );
            }
        }
        assert!(peer.open(&frame).is_ok());
    }
}
