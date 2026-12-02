//! Length-prefixed framing for stdio.
//!
//! Wire format per frame:
//!
//! ```text
//! +-------- 4 ---------+-------- 4 ----------+----- length -----+
//! | magic "JSON"/"BIN0"| length (big-endian) |   payload bytes  |
//! +--------------------+---------------------+------------------+
//! ```
//!
//! Binary frame payloads start with a 4-byte big-endian `stream_id`
//! followed by `length - 4` bytes of raw data.

use std::io::{Read, Write};

pub const JSON_MAGIC: [u8; 4] = *b"JSON";
pub const BIN_MAGIC: [u8; 4] = *b"BIN0";

/// Maximum payload size we ever accept. Acts as a safety valve so a
/// malformed length header can't make us allocate gigabytes.
pub const MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug)]
pub enum FrameError {
    Io(std::io::Error),
    BadMagic([u8; 4]),
    Oversized(usize),
    Eof,
}

impl std::fmt::Display for FrameError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(e) => write!(f, "io: {e}"),
            Self::BadMagic(m) => write!(f, "bad frame magic: {m:?}"),
            Self::Oversized(n) => write!(f, "frame size {n} exceeds limit"),
            Self::Eof => write!(f, "unexpected eof"),
        }
    }
}

impl std::error::Error for FrameError {}

impl From<std::io::Error> for FrameError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Frame {
    Json(Vec<u8>),
    Binary { stream_id: u32, data: Vec<u8> },
}

/// Write a JSON frame. `payload` is the already-serialised JSON bytes.
///
/// # Errors
/// Propagates IO errors from the underlying writer.
pub fn write_json<W: Write>(w: &mut W, payload: &[u8]) -> Result<(), FrameError> {
    if payload.len() > MAX_FRAME_BYTES {
        return Err(FrameError::Oversized(payload.len()));
    }
    w.write_all(&JSON_MAGIC)?;
    let len = u32::try_from(payload.len()).map_err(|_| FrameError::Oversized(payload.len()))?;
    w.write_all(&len.to_be_bytes())?;
    w.write_all(payload)?;
    w.flush()?;
    Ok(())
}

/// Write a binary frame.
///
/// # Errors
/// Propagates IO errors from the underlying writer.
pub fn write_binary<W: Write>(w: &mut W, stream_id: u32, data: &[u8]) -> Result<(), FrameError> {
    let total = 4 + data.len();
    if total > MAX_FRAME_BYTES {
        return Err(FrameError::Oversized(total));
    }
    w.write_all(&BIN_MAGIC)?;
    let len = u32::try_from(total).map_err(|_| FrameError::Oversized(total))?;
    w.write_all(&len.to_be_bytes())?;
    w.write_all(&stream_id.to_be_bytes())?;
    w.write_all(data)?;
    w.flush()?;
    Ok(())
}

/// Read the next frame. Returns `None` on clean EOF.
///
/// # Errors
/// Returns `FrameError` on malformed input or io failure.
pub fn read_frame<R: Read>(r: &mut R) -> Result<Option<Frame>, FrameError> {
    let mut magic = [0u8; 4];
    if !read_exact_or_eof(r, &mut magic)? {
        return Ok(None);
    }
    let mut len_buf = [0u8; 4];
    if !read_exact_or_eof(r, &mut len_buf)? {
        return Err(FrameError::Eof);
    }
    let len = u32::from_be_bytes(len_buf) as usize;
    if len > MAX_FRAME_BYTES {
        return Err(FrameError::Oversized(len));
    }

    match magic {
        m if m == JSON_MAGIC => {
            let mut buf = vec![0u8; len];
            r.read_exact(&mut buf)?;
            Ok(Some(Frame::Json(buf)))
        }
        m if m == BIN_MAGIC => {
            if len < 4 {
                return Err(FrameError::Oversized(len));
            }
            let mut sid_buf = [0u8; 4];
            r.read_exact(&mut sid_buf)?;
            let stream_id = u32::from_be_bytes(sid_buf);
            let mut data = vec![0u8; len - 4];
            r.read_exact(&mut data)?;
            Ok(Some(Frame::Binary { stream_id, data }))
        }
        other => Err(FrameError::BadMagic(other)),
    }
}

fn read_exact_or_eof<R: Read>(r: &mut R, buf: &mut [u8]) -> Result<bool, FrameError> {
    let mut read = 0;
    while read < buf.len() {
        match r.read(&mut buf[read..]) {
            Ok(0) if read == 0 => return Ok(false),
            Ok(0) => return Err(FrameError::Eof),
            Ok(n) => read += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(FrameError::Io(e)),
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::panic)]
    use super::*;
    use std::io::Cursor;

    #[test]
    fn json_frame_round_trip() {
        let mut buf = Vec::new();
        write_json(&mut buf, b"{\"hello\":1}").unwrap();
        let mut cur = Cursor::new(buf);
        match read_frame(&mut cur).unwrap() {
            Some(Frame::Json(p)) => assert_eq!(p, b"{\"hello\":1}"),
            other => panic!("unexpected frame: {other:?}"),
        }
    }

    #[test]
    fn binary_frame_round_trip_preserves_stream_id() {
        let mut buf = Vec::new();
        write_binary(&mut buf, 42, b"\x00\x01\x02").unwrap();
        let mut cur = Cursor::new(buf);
        match read_frame(&mut cur).unwrap() {
            Some(Frame::Binary { stream_id, data }) => {
                assert_eq!(stream_id, 42);
                assert_eq!(data, b"\x00\x01\x02");
            }
            other => panic!("unexpected frame: {other:?}"),
        }
    }

    #[test]
    fn clean_eof_returns_none() {
        let mut cur = Cursor::new(Vec::<u8>::new());
        assert!(read_frame(&mut cur).unwrap().is_none());
    }

    #[test]
    fn bad_magic_is_an_error() {
        let mut buf = Vec::new();
        buf.extend_from_slice(b"XXXX");
        buf.extend_from_slice(&0u32.to_be_bytes());
        let mut cur = Cursor::new(buf);
        match read_frame(&mut cur) {
            Err(FrameError::BadMagic(m)) => assert_eq!(&m, b"XXXX"),
            other => panic!("expected BadMagic, got {other:?}"),
        }
    }

    #[test]
    fn oversized_frame_is_rejected() {
        let mut buf = Vec::new();
        buf.extend_from_slice(&JSON_MAGIC);
        let oversize = u32::try_from(MAX_FRAME_BYTES + 1).unwrap();
        buf.extend_from_slice(&oversize.to_be_bytes());
        let mut cur = Cursor::new(buf);
        match read_frame(&mut cur) {
            Err(FrameError::Oversized(n)) => assert_eq!(n, MAX_FRAME_BYTES + 1),
            other => panic!("expected Oversized, got {other:?}"),
        }
    }

    #[test]
    fn truncated_header_after_first_byte_is_eof_error() {
        let mut cur = Cursor::new(b"JS".to_vec());
        match read_frame(&mut cur) {
            Err(FrameError::Eof) => {}
            other => panic!("expected Eof, got {other:?}"),
        }
    }
}
