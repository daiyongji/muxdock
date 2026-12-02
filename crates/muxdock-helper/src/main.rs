//! `muxdock-helper` — remote agent talked to over SSH stdio by muxdock.
//!
//! Reads framed requests from stdin, writes framed responses to stdout.
//! Diagnostic output goes to stderr.

// Rust 1.97 surfaces successful-link stderr through `linker_messages`. Zig
// 0.16 warns about rustc's generated `-Wl,-O1` even though it safely ignores
// that deprecated linker optimization hint. This is the only Zig-linked
// workspace binary, so keep the allowance scoped here.
#![allow(linker_messages)]

mod handlers;

use std::io::{BufReader, BufWriter, Write, stdin, stdout};

use muxdock_helper_proto::codec::{Frame, FrameError, read_frame, write_binary, write_json};
use muxdock_helper_proto::{ErrorCode, ErrorPayload, PROTOCOL_VERSION, Request, Response};

use handlers::{fs as fs_handlers, sessions, transfer::TransferTable};

const HELPER_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Protocol-version stamp embedded in the binary so `muxdock`'s build
/// script can detect a stale packaged helper at build time (see
/// `muxdock_helper_proto::protocol_stamp`). `#[used]` keeps the linker
/// from dropping it; it survives `strip` because strip removes symbols,
/// not referenced `.data`. `#[no_mangle]` is not needed — nothing reads
/// it by symbol, only by scanning the binary bytes for the magic.
#[used]
static PROTOCOL_STAMP: [u8; 16] = muxdock_helper_proto::protocol_stamp();

#[allow(clippy::significant_drop_tightening)]
fn main() {
    let mut input = BufReader::new(stdin().lock());
    let mut output = BufWriter::new(stdout().lock());
    let mut transfers = TransferTable::new();
    let mut handshook = false;

    eprintln!("[muxdock-helper] starting v{HELPER_VERSION}");

    loop {
        match read_frame(&mut input) {
            Ok(Some(Frame::Json(bytes))) => {
                let req: Request = match serde_json::from_slice(&bytes) {
                    Ok(r) => r,
                    Err(e) => {
                        let _ = send_error(
                            &mut output,
                            ErrorCode::BadRequest,
                            &format!("invalid request json: {e}"),
                        );
                        let _ = output.flush();
                        continue;
                    }
                };
                if matches!(req, Request::Shutdown) {
                    let _ = send(&mut output, &Response::ShutdownAck);
                    let _ = output.flush();
                    break;
                }
                let resp = dispatch(
                    &mut transfers,
                    &mut input,
                    &mut output,
                    &mut handshook,
                    &req,
                );
                if let Some(r) = resp {
                    let _ = send(&mut output, &r);
                }
                let _ = output.flush();
            }
            Ok(Some(Frame::Binary { stream_id, .. })) => {
                let _ = send_error(
                    &mut output,
                    ErrorCode::BadRequest,
                    &format!("unexpected binary frame for stream {stream_id}"),
                );
            }
            Ok(None) => {
                eprintln!("[muxdock-helper] stdin closed, exiting");
                break;
            }
            Err(FrameError::Io(e)) => {
                eprintln!("[muxdock-helper] read error: {e}");
                break;
            }
            Err(e) => {
                eprintln!("[muxdock-helper] frame error: {e}");
                let _ = send_error(
                    &mut output,
                    ErrorCode::BadRequest,
                    &format!("frame error: {e}"),
                );
            }
        }
    }
}

fn dispatch<R: std::io::Read, W: std::io::Write>(
    transfers: &mut TransferTable,
    input: &mut R,
    output: &mut W,
    handshook: &mut bool,
    req: &Request,
) -> Option<Response> {
    if !*handshook {
        return Some(handle_hello(handshook, req));
    }
    dispatch_post_hello(transfers, input, output, req)
}

fn handle_hello(handshook: &mut bool, req: &Request) -> Response {
    match req {
        Request::Hello {
            protocol_version, ..
        } => {
            if *protocol_version != PROTOCOL_VERSION {
                return Response::Error(ErrorPayload {
                    code: ErrorCode::ProtocolMismatch,
                    message: format!(
                        "helper protocol {PROTOCOL_VERSION}, client {protocol_version}"
                    ),
                });
            }
            *handshook = true;
            Response::HelloOk {
                protocol_version: PROTOCOL_VERSION,
                helper_version: HELPER_VERSION.to_string(),
            }
        }
        _ => Response::Error(ErrorPayload {
            code: ErrorCode::ProtocolMismatch,
            message: "expected Hello as first request".to_string(),
        }),
    }
}

fn dispatch_post_hello<R: std::io::Read, W: std::io::Write>(
    transfers: &mut TransferTable,
    input: &mut R,
    output: &mut W,
    req: &Request,
) -> Option<Response> {
    match req {
        Request::Hello { .. } => Some(Response::Error(ErrorPayload {
            code: ErrorCode::BadRequest,
            message: "Hello already received".to_string(),
        })),
        Request::ListClaudeSessions { project_path } => {
            Some(match sessions::list_claude_sessions(project_path) {
                Ok(items) => Response::Sessions { items },
                Err(e) => Response::Error(e),
            })
        }
        Request::ListCodexSessions { project_path } => {
            Some(match sessions::list_codex_sessions(project_path) {
                Ok(items) => Response::Sessions { items },
                Err(e) => Response::Error(e),
            })
        }
        Request::ListOpencodeSessions => Some(match sessions::list_opencode_sessions() {
            Ok(items) => Response::Sessions { items },
            Err(e) => Response::Error(e),
        }),
        Request::Stat { path } => Some(match fs_handlers::stat(path) {
            Ok(v) => Response::Stat(v),
            Err(e) => Response::Error(e),
        }),
        Request::ListDir { path, hidden } => Some(match fs_handlers::list_dir(path, *hidden) {
            Ok(items) => Response::DirEntries { items },
            Err(e) => Response::Error(e),
        }),
        Request::UploadStart { path, size, mode } => {
            Some(match transfers.upload_start(path, *size, *mode) {
                Ok(stream_id) => Response::UploadStarted { stream_id },
                Err(e) => Response::Error(e),
            })
        }
        Request::UploadChunk { stream_id } => {
            Some(handle_upload_chunk(transfers, input, *stream_id))
        }
        Request::UploadFinish { stream_id, sha256 } => {
            Some(match transfers.upload_finish(*stream_id, sha256) {
                Ok(()) => Response::UploadCommitted {
                    stream_id: *stream_id,
                },
                Err(e) => Response::Error(e),
            })
        }
        Request::DownloadStart { path } => Some(match transfers.download_start(path) {
            Ok((stream_id, size)) => Response::DownloadStarted { stream_id, size },
            Err(e) => Response::Error(e),
        }),
        Request::DownloadNext {
            stream_id,
            max_bytes,
        } => Some(handle_download_next(
            transfers, output, *stream_id, *max_bytes,
        )),
        Request::DockStats {
            project_path,
            session_id,
            model,
            params,
        } => Some(Response::DockStats(handlers::dock_stats::compute(
            project_path,
            session_id,
            model,
            params,
        ))),
        Request::Shutdown => None,
    }
}

fn handle_upload_chunk<R: std::io::Read>(
    transfers: &mut TransferTable,
    input: &mut R,
    stream_id: u32,
) -> Response {
    match read_frame(input) {
        Ok(Some(Frame::Binary {
            stream_id: sid,
            data,
        })) if sid == stream_id => match transfers.upload_chunk(stream_id, &data) {
            Ok(()) => Response::UploadAccepted { stream_id },
            Err(e) => Response::Error(e),
        },
        Ok(Some(other)) => Response::Error(ErrorPayload {
            code: ErrorCode::BadRequest,
            message: format!("expected binary frame for stream {stream_id}, got {other:?}"),
        }),
        Ok(None) => Response::Error(ErrorPayload {
            code: ErrorCode::Io,
            message: "eof while reading upload chunk".to_string(),
        }),
        Err(e) => Response::Error(ErrorPayload {
            code: ErrorCode::Io,
            message: e.to_string(),
        }),
    }
}

fn handle_download_next<W: std::io::Write>(
    transfers: &mut TransferTable,
    output: &mut W,
    stream_id: u32,
    max_bytes: u32,
) -> Response {
    match transfers.download_next(stream_id, max_bytes) {
        Ok((data, eof)) => {
            if let Err(e) = write_binary(output, stream_id, &data) {
                eprintln!("[muxdock-helper] download binary write failed: {e}");
            }
            Response::DownloadChunk { stream_id, eof }
        }
        Err(e) => Response::Error(e),
    }
}

fn send<W: std::io::Write>(w: &mut W, resp: &Response) -> Result<(), FrameError> {
    let body = serde_json::to_vec(resp).map_err(|e| FrameError::Io(std::io::Error::other(e)))?;
    write_json(w, &body)
}

fn send_error<W: std::io::Write>(
    w: &mut W,
    code: ErrorCode,
    message: &str,
) -> Result<(), FrameError> {
    send(
        w,
        &Response::Error(ErrorPayload {
            code,
            message: message.to_string(),
        }),
    )
}
