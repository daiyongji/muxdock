//! Spawns a real `muxdock-helper` child process, drives it over its
//! stdin/stdout, exercises the full protocol round-trip.

#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]

use std::io::{BufReader, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::Duration;

use muxdock_helper_proto::codec::{Frame, read_frame, write_binary, write_json};
use muxdock_helper_proto::{ErrorCode, PROTOCOL_VERSION, Request, Response};
use sha2::{Digest, Sha256};

struct Helper {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

impl Helper {
    fn spawn() -> Self {
        let bin = env!("CARGO_BIN_EXE_muxdock-helper");
        let mut child = Command::new(bin)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn muxdock-helper");
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        Self {
            child,
            stdin,
            stdout,
        }
    }

    fn send(&mut self, req: &Request) {
        let body = serde_json::to_vec(req).unwrap();
        write_json(&mut self.stdin, &body).unwrap();
        self.stdin.flush().unwrap();
    }

    fn send_binary(&mut self, stream_id: u32, data: &[u8]) {
        write_binary(&mut self.stdin, stream_id, data).unwrap();
        self.stdin.flush().unwrap();
    }

    fn recv(&mut self) -> Frame {
        read_frame(&mut self.stdout)
            .expect("read frame")
            .expect("got eof")
    }

    fn recv_response(&mut self) -> Response {
        match self.recv() {
            Frame::Json(body) => serde_json::from_slice(&body).expect("decode response"),
            Frame::Binary { stream_id, .. } => {
                panic!("expected JSON, got binary stream {stream_id}")
            }
        }
    }

    fn shutdown(mut self) {
        self.send(&Request::Shutdown);
        match self.recv_response() {
            Response::ShutdownAck => {}
            other => panic!("expected ShutdownAck, got {other:?}"),
        }
        self.child.wait_timeout_or_kill(Duration::from_secs(2));
    }
}

trait WaitTimeoutExt {
    fn wait_timeout_or_kill(&mut self, dur: Duration);
}

impl WaitTimeoutExt for Child {
    fn wait_timeout_or_kill(&mut self, dur: Duration) {
        let start = std::time::Instant::now();
        loop {
            match self.try_wait() {
                Ok(Some(_)) => return,
                Ok(None) if start.elapsed() < dur => std::thread::sleep(Duration::from_millis(20)),
                Ok(None) => {
                    let _ = self.kill();
                    let _ = self.wait();
                    return;
                }
                Err(_) => {
                    let _ = self.kill();
                    return;
                }
            }
        }
    }
}

fn handshake(helper: &mut Helper) {
    helper.send(&Request::Hello {
        protocol_version: PROTOCOL_VERSION,
        muxdock_version: "test".into(),
    });
    match helper.recv_response() {
        Response::HelloOk {
            protocol_version, ..
        } => assert_eq!(protocol_version, PROTOCOL_VERSION),
        other => panic!("expected HelloOk, got {other:?}"),
    }
}

#[test]
fn protocol_mismatch_is_reported() {
    let mut helper = Helper::spawn();
    helper.send(&Request::Hello {
        protocol_version: 9999,
        muxdock_version: "test".into(),
    });
    match helper.recv_response() {
        Response::Error(p) => assert_eq!(p.code, ErrorCode::ProtocolMismatch),
        other => panic!("unexpected: {other:?}"),
    }
    helper.send(&Request::Shutdown);
    let _ = helper.recv_response();
    let _ = helper.child.kill();
}

#[test]
fn requests_before_hello_are_rejected() {
    let mut helper = Helper::spawn();
    helper.send(&Request::ListCodexSessions {
        project_path: "/anywhere".to_string(),
    });
    match helper.recv_response() {
        Response::Error(p) => assert_eq!(p.code, ErrorCode::ProtocolMismatch),
        other => panic!("unexpected: {other:?}"),
    }
    helper.send(&Request::Shutdown);
    let _ = helper.recv_response();
    let _ = helper.child.kill();
}

#[test]
fn upload_then_download_round_trips_bytes() {
    let mut helper = Helper::spawn();
    handshake(&mut helper);

    let tmp = std::env::temp_dir().join("muxdock_helper_e2e_upload");
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();
    let target = tmp.join("blob.bin");

    let payload: Vec<u8> = (0..5000u32).flat_map(u32::to_be_bytes).collect();
    let mut hasher = Sha256::new();
    hasher.update(&payload);
    let sha = {
        let h = hasher.finalize();
        let mut s = String::new();
        for b in h {
            use std::fmt::Write as _;
            let _ = write!(&mut s, "{b:02x}");
        }
        s
    };

    helper.send(&Request::UploadStart {
        path: target.to_string_lossy().into_owned(),
        size: payload.len() as u64,
        mode: 0o644,
    });
    let stream_id = match helper.recv_response() {
        Response::UploadStarted { stream_id } => stream_id,
        other => panic!("expected UploadStarted, got {other:?}"),
    };

    for chunk in payload.chunks(1024) {
        helper.send(&Request::UploadChunk { stream_id });
        helper.send_binary(stream_id, chunk);
        match helper.recv_response() {
            Response::UploadAccepted { stream_id: s } => assert_eq!(s, stream_id),
            other => panic!("expected UploadAccepted, got {other:?}"),
        }
    }

    helper.send(&Request::UploadFinish {
        stream_id,
        sha256: sha,
    });
    match helper.recv_response() {
        Response::UploadCommitted { .. } => {}
        other => panic!("expected UploadCommitted, got {other:?}"),
    }
    assert_eq!(std::fs::read(&target).unwrap(), payload);

    helper.send(&Request::DownloadStart {
        path: target.to_string_lossy().into_owned(),
    });
    let (download_id, size) = match helper.recv_response() {
        Response::DownloadStarted { stream_id, size } => (stream_id, size),
        other => panic!("expected DownloadStarted, got {other:?}"),
    };
    assert_eq!(usize::try_from(size).unwrap(), payload.len());

    let mut got = Vec::new();
    loop {
        helper.send(&Request::DownloadNext {
            stream_id: download_id,
            max_bytes: 1024,
        });
        let bin = match helper.recv() {
            Frame::Binary { stream_id, data } => {
                assert_eq!(stream_id, download_id);
                data
            }
            Frame::Json(body) => {
                let resp: Response = serde_json::from_slice(&body).unwrap();
                panic!("expected binary, got {resp:?}");
            }
        };
        got.extend_from_slice(&bin);
        let chunk_resp = helper.recv_response();
        if let Response::DownloadChunk { eof, .. } = chunk_resp {
            if eof {
                break;
            }
        } else {
            panic!("expected DownloadChunk, got {chunk_resp:?}");
        }
    }
    assert_eq!(got, payload);

    let _ = std::fs::remove_dir_all(&tmp);

    helper.shutdown();
}
