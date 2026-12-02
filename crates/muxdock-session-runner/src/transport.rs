use std::io::{self, Read, Write};
use std::time::Duration;

use muxdock_platform::host_service::LocalStream;
use serde::{Serialize, de::DeserializeOwned};

use crate::protocol::{REQUEST_MAX_BYTES, RESPONSE_MAX_BYTES, RunnerReply, RunnerRequest};

/// Perform one authenticated request. A transport error is an uncertain result:
/// callers must inspect state, never blindly replay input or lifecycle actions.
///
/// # Errors
/// Returns connection, timeout, framing or serialization errors.
pub fn request(endpoint: &str, request: &RunnerRequest) -> io::Result<RunnerReply> {
    let mut stream = LocalStream::connect(endpoint)?;
    configure(&stream)?;
    write_frame(&mut stream, request, REQUEST_MAX_BYTES)?;
    read_frame(&mut stream, RESPONSE_MAX_BYTES)
}

pub(crate) fn configure(stream: &LocalStream) -> io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))
}

pub(crate) fn read_frame<T: DeserializeOwned>(
    stream: &mut impl Read,
    limit: usize,
) -> io::Result<T> {
    let mut header = [0_u8; 4];
    stream.read_exact(&mut header)?;
    let length = u32::from_be_bytes(header) as usize;
    if length == 0 || length > limit {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "IPC frame exceeds bounds",
        ));
    }
    let mut body = vec![0; length];
    stream.read_exact(&mut body)?;
    serde_json::from_slice(&body).map_err(io::Error::other)
}

pub(crate) fn write_frame(
    stream: &mut impl Write,
    value: &impl Serialize,
    limit: usize,
) -> io::Result<()> {
    let body = serde_json::to_vec(value).map_err(io::Error::other)?;
    if body.len() > limit {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "IPC frame exceeds bounds",
        ));
    }
    let length = u32::try_from(body.len()).map_err(io::Error::other)?;
    stream.write_all(&length.to_be_bytes())?;
    stream.write_all(&body)?;
    stream.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_oversize_before_body_allocation() {
        let mut input = &u32::MAX.to_be_bytes()[..];
        assert!(read_frame::<RunnerRequest>(&mut input, REQUEST_MAX_BYTES).is_err());
    }
}
