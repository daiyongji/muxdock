//! Typed RPC client around `Transport`.

use std::fs::File;
use std::io::{Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};

use muxdock_helper_proto::codec::Frame;
use muxdock_helper_proto::{
    DockStatsWire, ErrorCode, ErrorPayload, PROTOCOL_VERSION, Request, Response, SessionMeta,
    StatMeta,
};
use sha2::{Digest, Sha256};

use crate::configure_background_command;
use crate::remote::transport::{Transport, TransportError};

const UPLOAD_CHUNK_BYTES: usize = 256 * 1024;
const DOWNLOAD_MAX_BYTES: u32 = 256 * 1024;

#[derive(Debug)]
pub enum RemoteError {
    Transport(TransportError),
    Protocol(ErrorPayload),
    Spawn(std::io::Error),
    Io(std::io::Error),
}

impl std::fmt::Display for RemoteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Transport(e) => write!(f, "transport: {e}"),
            Self::Protocol(p) => write!(f, "{}: {}", code_label(p.code), p.message),
            Self::Spawn(e) => write!(f, "spawn: {e}"),
            Self::Io(e) => write!(f, "io: {e}"),
        }
    }
}

impl std::error::Error for RemoteError {}

const fn code_label(code: ErrorCode) -> &'static str {
    match code {
        ErrorCode::ProtocolMismatch => "protocol mismatch",
        ErrorCode::NotFound => "not found",
        ErrorCode::PermissionDenied => "permission denied",
        ErrorCode::Io => "io",
        ErrorCode::BadRequest => "bad request",
        ErrorCode::Internal => "internal",
    }
}

impl From<TransportError> for RemoteError {
    fn from(e: TransportError) -> Self {
        Self::Transport(e)
    }
}

impl From<ErrorPayload> for RemoteError {
    fn from(p: ErrorPayload) -> Self {
        Self::Protocol(p)
    }
}

pub struct RemoteClient {
    transport: Transport,
    call_timeout: std::time::Duration,
}

impl RemoteClient {
    /// Spawn a child process running the helper. Used by integration
    /// tests; production callers go through `config::spawn_helper`.
    ///
    /// # Errors
    /// Returns `RemoteError::Spawn` if the binary fails to start.
    pub fn from_command(mut cmd: Command) -> Result<Self, RemoteError> {
        configure_background_command(&mut cmd);
        // Inherit stderr so helper panics / SSH errors surface in the parent
        // console instead of being swallowed by an undrained pipe.
        let child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(RemoteError::Spawn)?;
        Ok(Self {
            transport: Transport::new(child),
            // Generous default; production callers override via set_call_timeout.
            call_timeout: std::time::Duration::from_secs(30),
        })
    }

    /// Perform the Hello handshake. Must be called before any other RPC.
    ///
    /// # Errors
    /// Returns the protocol error verbatim when the helper rejects us.
    pub fn handshake(&mut self, muxdock_version: &str) -> Result<String, RemoteError> {
        let _kill = crate::proc_kill::arm_kill(self.transport.child_id(), self.call_timeout);
        self.transport.send(&Request::Hello {
            protocol_version: PROTOCOL_VERSION,
            muxdock_version: muxdock_version.to_string(),
        })?;
        match self.transport.recv_response()? {
            Response::HelloOk { helper_version, .. } => Ok(helper_version),
            Response::Error(p) => Err(RemoteError::Protocol(p)),
            other => Err(RemoteError::Protocol(ErrorPayload {
                code: ErrorCode::Internal,
                message: format!("unexpected response to Hello: {other:?}"),
            })),
        }
    }

    /// # Errors
    /// Propagates protocol errors.
    pub fn list_claude_sessions(
        &mut self,
        project_path: &str,
    ) -> Result<Vec<SessionMeta>, RemoteError> {
        let _kill = crate::proc_kill::arm_kill(self.transport.child_id(), self.call_timeout);
        self.transport.send(&Request::ListClaudeSessions {
            project_path: project_path.to_string(),
        })?;
        match self.transport.recv_response()? {
            Response::Sessions { items } => Ok(items),
            Response::Error(p) => Err(RemoteError::Protocol(p)),
            other => Err(RemoteError::Protocol(ErrorPayload {
                code: ErrorCode::Internal,
                message: format!("unexpected response: {other:?}"),
            })),
        }
    }

    /// # Errors
    /// Propagates protocol errors.
    pub fn list_codex_sessions(
        &mut self,
        project_path: &str,
    ) -> Result<Vec<SessionMeta>, RemoteError> {
        let _kill = crate::proc_kill::arm_kill(self.transport.child_id(), self.call_timeout);
        self.transport.send(&Request::ListCodexSessions {
            project_path: project_path.to_string(),
        })?;
        match self.transport.recv_response()? {
            Response::Sessions { items } => Ok(items),
            Response::Error(p) => Err(RemoteError::Protocol(p)),
            other => Err(RemoteError::Protocol(ErrorPayload {
                code: ErrorCode::Internal,
                message: format!("unexpected response: {other:?}"),
            })),
        }
    }

    /// # Errors
    /// Propagates protocol errors.
    pub fn list_opencode_sessions(&mut self) -> Result<Vec<SessionMeta>, RemoteError> {
        let _kill = crate::proc_kill::arm_kill(self.transport.child_id(), self.call_timeout);
        self.transport.send(&Request::ListOpencodeSessions)?;
        match self.transport.recv_response()? {
            Response::Sessions { items } => Ok(items),
            Response::Error(p) => Err(RemoteError::Protocol(p)),
            other => Err(RemoteError::Protocol(ErrorPayload {
                code: ErrorCode::Internal,
                message: format!("unexpected response: {other:?}"),
            })),
        }
    }

    /// Request Agent Dock stats (git, session usage, subscription) for one
    /// session, computed on the remote host.
    ///
    /// # Errors
    /// Propagates protocol errors.
    pub fn dock_stats(
        &mut self,
        project_path: &str,
        session_id: &str,
        model: &str,
        params: std::collections::BTreeMap<String, String>,
    ) -> Result<DockStatsWire, RemoteError> {
        let _kill = crate::proc_kill::arm_kill(self.transport.child_id(), self.call_timeout);
        self.transport.send(&Request::DockStats {
            project_path: project_path.to_string(),
            session_id: session_id.to_string(),
            model: model.to_string(),
            params,
        })?;
        match self.transport.recv_response()? {
            Response::DockStats(w) => Ok(w),
            Response::Error(p) => Err(RemoteError::Protocol(p)),
            other => Err(RemoteError::Protocol(ErrorPayload {
                code: ErrorCode::Internal,
                message: format!("unexpected response: {other:?}"),
            })),
        }
    }

    /// Stat a remote path. Returns `Err` (NotFound) when the path doesn't
    /// exist — callers use that to flash "not found".
    ///
    /// # Errors
    /// Propagates protocol errors (incl. NotFound for a missing path).
    pub fn stat(&mut self, path: &str) -> Result<StatMeta, RemoteError> {
        let _kill = crate::proc_kill::arm_kill(self.transport.child_id(), self.call_timeout);
        self.transport.send(&Request::Stat {
            path: path.to_string(),
        })?;
        match self.transport.recv_response()? {
            Response::Stat(m) => Ok(m),
            Response::Error(p) => Err(RemoteError::Protocol(p)),
            other => Err(RemoteError::Protocol(ErrorPayload {
                code: ErrorCode::Internal,
                message: format!("unexpected response to Stat: {other:?}"),
            })),
        }
    }

    /// # Errors
    /// Propagates protocol errors.
    pub fn shutdown(mut self) -> Result<(), RemoteError> {
        let _kill = crate::proc_kill::arm_kill(self.transport.child_id(), self.call_timeout);
        self.transport.send(&Request::Shutdown)?;
        match self.transport.recv_response()? {
            Response::ShutdownAck => Ok(()),
            other => Err(RemoteError::Protocol(ErrorPayload {
                code: ErrorCode::Internal,
                message: format!("expected ShutdownAck, got {other:?}"),
            })),
        }
    }

    /// Set the per-probe-RPC deadline. Each probe-class call kills the helper
    /// child if its response does not arrive within this duration, so a wedged
    /// remote cannot strand the read forever.
    pub fn set_call_timeout(&mut self, d: std::time::Duration) {
        self.call_timeout = d;
    }

    /// Expose for tests / future transfer impl.
    pub fn transport_mut(&mut self) -> &mut Transport {
        &mut self.transport
    }

    /// Upload a local file to the remote `path`. Computes SHA-256 over
    /// the bytes streamed and sends it with `UploadFinish` so the helper
    /// can verify before the atomic rename.
    ///
    /// # Errors
    /// Returns `RemoteError` on IO, transport, or protocol failures.
    pub fn upload(&mut self, local: &Path, remote_path: &str) -> Result<(), RemoteError> {
        self.upload_with_progress(local, remote_path, |_| {})
    }

    /// Upload a local file while reporting each chunk only after the remote
    /// helper has accepted it. The callback receives the accepted byte count
    /// for that chunk, so callers can aggregate progress across a batch without
    /// treating bytes merely written to the SSH pipe as committed progress.
    ///
    /// # Errors
    /// Returns `RemoteError` on IO, transport, or protocol failures.
    pub fn upload_with_progress(
        &mut self,
        local: &Path,
        remote_path: &str,
        mut on_chunk_accepted: impl FnMut(u64),
    ) -> Result<(), RemoteError> {
        let mut file = File::open(local).map_err(RemoteError::Io)?;
        let size = file.metadata().map_err(RemoteError::Io)?.len();

        self.transport.send(&Request::UploadStart {
            path: remote_path.to_string(),
            size,
            mode: 0o644,
        })?;
        let stream_id = match self.transport.recv_response()? {
            Response::UploadStarted { stream_id } => stream_id,
            Response::Error(p) => return Err(RemoteError::Protocol(p)),
            other => {
                return Err(RemoteError::Protocol(ErrorPayload {
                    code: ErrorCode::Internal,
                    message: format!("expected UploadStarted, got {other:?}"),
                }));
            }
        };

        let mut hasher = Sha256::new();
        let mut buf = vec![0u8; UPLOAD_CHUNK_BYTES];
        loop {
            let n = file.read(&mut buf).map_err(RemoteError::Io)?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
            self.transport.send(&Request::UploadChunk { stream_id })?;
            self.transport.send_binary(stream_id, &buf[..n])?;
            match self.transport.recv_response()? {
                Response::UploadAccepted { stream_id: sid } if sid == stream_id => {
                    on_chunk_accepted(n as u64);
                }
                Response::Error(p) => return Err(RemoteError::Protocol(p)),
                other => {
                    return Err(RemoteError::Protocol(ErrorPayload {
                        code: ErrorCode::Internal,
                        message: format!("expected UploadAccepted, got {other:?}"),
                    }));
                }
            }
        }

        let sha = hex(&hasher.finalize());
        self.transport.send(&Request::UploadFinish {
            stream_id,
            sha256: sha,
        })?;
        match self.transport.recv_response()? {
            Response::UploadCommitted { .. } => Ok(()),
            Response::Error(p) => Err(RemoteError::Protocol(p)),
            other => Err(RemoteError::Protocol(ErrorPayload {
                code: ErrorCode::Internal,
                message: format!("expected UploadCommitted, got {other:?}"),
            })),
        }
    }

    /// Download `remote_path` to the local file.
    ///
    /// # Errors
    /// Returns `RemoteError` on IO, transport, or protocol failures.
    pub fn download(&mut self, remote_path: &str, local: &Path) -> Result<(), RemoteError> {
        self.download_with_limit(remote_path, local, u64::MAX)
    }

    /// Download one remote file while enforcing a hard byte ceiling from the
    /// helper's initial size declaration through every received chunk.
    ///
    /// This is intentionally a client-side policy: it reuses the existing
    /// helper wire protocol, so callers can add bounded transfers without a
    /// helper protocol bump or repackaging the embedded helper.
    ///
    /// # Errors
    ///
    /// Returns a protocol error when the helper declares or streams more than
    /// `max_bytes`, or when the streamed byte count differs from its declared
    /// size. Transport and local-file failures are returned unchanged.
    pub fn download_with_limit(
        &mut self,
        remote_path: &str,
        local: &Path,
        max_bytes: u64,
    ) -> Result<(), RemoteError> {
        let start_kill = crate::proc_kill::arm_kill(self.transport.child_id(), self.call_timeout);
        self.transport.send(&Request::DownloadStart {
            path: remote_path.to_string(),
        })?;
        let (stream_id, declared_size) = match self.transport.recv_response()? {
            Response::DownloadStarted { stream_id, size } => (stream_id, size),
            Response::Error(p) => return Err(RemoteError::Protocol(p)),
            other => {
                return Err(RemoteError::Protocol(ErrorPayload {
                    code: ErrorCode::Internal,
                    message: format!("expected DownloadStarted, got {other:?}"),
                }));
            }
        };
        drop(start_kill);
        if declared_size > max_bytes {
            return Err(download_limit_error(declared_size, max_bytes));
        }

        let mut file = File::create(local).map_err(RemoteError::Io)?;
        let mut received = 0_u64;
        loop {
            // Bound each request/response exchange, not the whole download:
            // a slow transfer may legitimately exceed `call_timeout` overall,
            // but a wedged helper must not strand a spawn_blocking thread.
            let chunk_kill =
                crate::proc_kill::arm_kill(self.transport.child_id(), self.call_timeout);
            self.transport.send(&Request::DownloadNext {
                stream_id,
                max_bytes: DOWNLOAD_MAX_BYTES,
            })?;
            let bin = match self.transport.recv_frame()? {
                Frame::Binary {
                    stream_id: sid,
                    data,
                } if sid == stream_id => data,
                Frame::Binary { stream_id: sid, .. } => {
                    return Err(RemoteError::Protocol(ErrorPayload {
                        code: ErrorCode::Internal,
                        message: format!("wrong stream id: expected {stream_id}, got {sid}"),
                    }));
                }
                Frame::Json(body) => {
                    let resp: Response = serde_json::from_slice(&body).map_err(|e| {
                        RemoteError::Protocol(ErrorPayload {
                            code: ErrorCode::Internal,
                            message: format!("decode err: {e}"),
                        })
                    })?;
                    return Err(RemoteError::Protocol(ErrorPayload {
                        code: ErrorCode::Internal,
                        message: format!("expected binary, got {resp:?}"),
                    }));
                }
            };
            let next_received =
                checked_download_total(received, bin.len(), declared_size, max_bytes)?;

            match self.transport.recv_response()? {
                Response::DownloadChunk {
                    stream_id: response_stream_id,
                    eof,
                } if response_stream_id == stream_id => {
                    file.write_all(&bin).map_err(RemoteError::Io)?;
                    received = next_received;
                    if eof {
                        break;
                    }
                }
                Response::DownloadChunk {
                    stream_id: response_stream_id,
                    ..
                } => {
                    return Err(RemoteError::Protocol(ErrorPayload {
                        code: ErrorCode::Internal,
                        message: format!(
                            "wrong download response stream id: expected {stream_id}, got {response_stream_id}"
                        ),
                    }));
                }
                Response::Error(p) => return Err(RemoteError::Protocol(p)),
                other => {
                    return Err(RemoteError::Protocol(ErrorPayload {
                        code: ErrorCode::Internal,
                        message: format!("expected DownloadChunk, got {other:?}"),
                    }));
                }
            }
            drop(chunk_kill);
        }
        if received != declared_size {
            return Err(RemoteError::Protocol(ErrorPayload {
                code: ErrorCode::Io,
                message: format!(
                    "download size changed: declared {declared_size} bytes, received {received}"
                ),
            }));
        }

        Ok(())
    }
}

fn download_limit_error(received: u64, max_bytes: u64) -> RemoteError {
    RemoteError::Protocol(ErrorPayload {
        code: ErrorCode::BadRequest,
        message: format!("download exceeds {max_bytes} byte limit ({received} bytes)"),
    })
}

fn checked_download_total(
    received: u64,
    chunk_len: usize,
    declared_size: u64,
    max_bytes: u64,
) -> Result<u64, RemoteError> {
    let chunk_len = u64::try_from(chunk_len).unwrap_or(u64::MAX);
    let ceiling = max_bytes.min(declared_size);
    let next_received = received
        .checked_add(chunk_len)
        .ok_or_else(|| download_limit_error(u64::MAX, ceiling))?;
    if next_received > ceiling {
        return Err(download_limit_error(next_received, ceiling));
    }
    Ok(next_received)
}

fn hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut s, "{b:02x}");
    }
    s
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use std::time::{Duration, Instant};

    /// A child that sleeps without ever speaking the protocol — stands in for a
    /// wedged remote helper whose stdout never produces a response frame. Direct
    /// binary (not `cmd /C` / `sh -c`): the watchdog kills `child.id()`, which
    /// must be the process holding the stdout pipe, else it never EOFs on kill.
    fn sleeper_cmd(secs: u32) -> Command {
        #[cfg(windows)]
        {
            // `waitfor` blocks silently (nothing on stdout) up to `secs` for a
            // signal that never arrives — a *direct* binary whose pid owns the
            // stdout pipe, so the watchdog kill EOFs the read. (ping would emit a
            // stdout banner and trip a frame-parse error before the timeout,
            // never exercising the kill — the bug this fix closes.)
            static NEXT_SIGNAL_ID: std::sync::atomic::AtomicU64 =
                std::sync::atomic::AtomicU64::new(0);
            let signal_id = NEXT_SIGNAL_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let signal = format!("MuxDockWedgedHelperSignal{}{signal_id}", std::process::id());
            let mut c = Command::new("waitfor");
            c.args(["/t", &secs.to_string(), &signal]);
            c
        }
        #[cfg(not(windows))]
        {
            let mut c = Command::new("sleep");
            c.arg(secs.to_string());
            c
        }
    }

    #[test]
    fn handshake_on_a_wedged_helper_is_killed_within_the_timeout() {
        let mut client = RemoteClient::from_command(sleeper_cmd(30)).unwrap();
        client.set_call_timeout(Duration::from_secs(1));
        let start = Instant::now();
        let res = client.handshake("test");
        let elapsed = start.elapsed();
        assert!(
            res.is_err(),
            "a wedged helper handshake must error, not hang"
        );
        assert!(
            elapsed >= Duration::from_millis(800),
            "must block until the ~1s watchdog kill, not return early ({elapsed:?}) — \
             a sub-second return means the read errored on child output instead of \
             being killed, so the watchdog wiring is untested"
        );
        assert!(
            elapsed < Duration::from_secs(8),
            "handshake should return near the 1s timeout, took {elapsed:?}"
        );
    }

    #[test]
    fn download_start_on_a_wedged_helper_is_killed_within_the_timeout() {
        let mut client = RemoteClient::from_command(sleeper_cmd(30)).unwrap();
        client.set_call_timeout(Duration::from_secs(1));
        let local =
            std::env::temp_dir().join(format!("muxdock-wedged-download-{}", std::process::id()));
        let start = Instant::now();
        let res = client.download_with_limit("/remote/report.pdf", &local, 1024);
        let elapsed = start.elapsed();
        assert!(res.is_err(), "a wedged download must error, not hang");
        assert!(
            elapsed >= Duration::from_millis(800),
            "must block until the ~1s watchdog kill, not return early ({elapsed:?})"
        );
        assert!(
            elapsed < Duration::from_secs(8),
            "download should return near the 1s inactivity timeout, took {elapsed:?}"
        );
        assert!(!local.exists());
    }

    #[test]
    fn bounded_download_progress_accepts_only_bytes_within_both_ceilings() {
        assert_eq!(checked_download_total(4, 3, 10, 8).unwrap(), 7);

        let error = checked_download_total(7, 2, 10, 8).unwrap_err();
        assert!(matches!(
            error,
            RemoteError::Protocol(ErrorPayload {
                code: ErrorCode::BadRequest,
                ..
            })
        ));
    }

    #[test]
    fn bounded_download_progress_rejects_bytes_past_the_declared_size() {
        let error = checked_download_total(5, 1, 5, 20).unwrap_err();
        assert!(matches!(
            error,
            RemoteError::Protocol(ref payload)
                if payload.code == ErrorCode::BadRequest
                    && payload.message.contains("5 byte limit")
        ));
    }
}
