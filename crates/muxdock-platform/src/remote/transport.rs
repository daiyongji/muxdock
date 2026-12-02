//! Wraps a child process's stdio with a frame codec and JSON
//! serialisation for `muxdock-helper-proto::Request` / `Response`.

use std::io::{BufReader, BufWriter, Write};
use std::process::{Child, ChildStdin, ChildStdout};

use muxdock_helper_proto::codec::{Frame, FrameError, read_frame, write_binary, write_json};
use muxdock_helper_proto::{Request, Response};

#[derive(Debug)]
pub enum TransportError {
    Frame(FrameError),
    SerdeJson(serde_json::Error),
    Eof,
}

impl std::fmt::Display for TransportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Frame(e) => write!(f, "frame: {e}"),
            Self::SerdeJson(e) => write!(f, "json: {e}"),
            Self::Eof => write!(f, "helper closed the connection"),
        }
    }
}

impl std::error::Error for TransportError {}

impl From<FrameError> for TransportError {
    fn from(e: FrameError) -> Self {
        Self::Frame(e)
    }
}

impl From<serde_json::Error> for TransportError {
    fn from(e: serde_json::Error) -> Self {
        Self::SerdeJson(e)
    }
}

pub struct Transport {
    child: Child,
    stdin: BufWriter<ChildStdin>,
    stdout: BufReader<ChildStdout>,
}

impl Transport {
    /// Wraps a child process whose stdin and stdout were spawned with
    /// `Stdio::piped()`.
    ///
    /// # Panics
    /// Panics if the child was not configured with piped stdin and stdout.
    #[must_use]
    #[allow(clippy::expect_used)] // contract: piped stdio is a Spawn invariant
    pub fn new(mut child: Child) -> Self {
        let stdin = BufWriter::new(child.stdin.take().expect("piped stdin"));
        let stdout = BufReader::new(child.stdout.take().expect("piped stdout"));
        Self {
            child,
            stdin,
            stdout,
        }
    }

    /// # Errors
    /// Returns `TransportError` on IO / encoding failures.
    pub fn send(&mut self, req: &Request) -> Result<(), TransportError> {
        let body = serde_json::to_vec(req)?;
        write_json(&mut self.stdin, &body)?;
        self.stdin.flush().map_err(FrameError::Io)?;
        Ok(())
    }

    /// # Errors
    /// Returns `TransportError` on IO / encoding failures.
    pub fn send_binary(&mut self, stream_id: u32, data: &[u8]) -> Result<(), TransportError> {
        write_binary(&mut self.stdin, stream_id, data)?;
        self.stdin.flush().map_err(FrameError::Io)?;
        Ok(())
    }

    /// Receive any frame.
    ///
    /// # Errors
    /// Returns `TransportError::Eof` on clean close, other variants on
    /// malformed input.
    pub fn recv_frame(&mut self) -> Result<Frame, TransportError> {
        read_frame(&mut self.stdout)?.ok_or(TransportError::Eof)
    }

    /// Receive a JSON Response. Fails if the next frame is binary.
    ///
    /// # Errors
    /// Returns `TransportError` on EOF, malformed frames, or non-JSON.
    pub fn recv_response(&mut self) -> Result<Response, TransportError> {
        match self.recv_frame()? {
            Frame::Json(body) => Ok(serde_json::from_slice(&body)?),
            Frame::Binary { stream_id, .. } => Err(TransportError::Frame(FrameError::BadMagic(
                u32::to_be_bytes(stream_id),
            ))),
        }
    }

    /// OS process id of the child, for the kill watchdog.
    #[must_use]
    pub fn child_id(&self) -> u32 {
        self.child.id()
    }

    pub fn child_mut(&mut self) -> &mut Child {
        &mut self.child
    }
}

impl Drop for Transport {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
