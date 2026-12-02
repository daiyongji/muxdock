//! Local bridge from the Orchestrator web host to the real MuxDock session arena.
//!
//! The web process never starts an Agent. It submits an original Manager Run to
//! this process, and the GUI thread creates the child/runtime/tab through the
//! normal MuxDock session arena. The endpoint is loopback-only and the
//! descriptor contains a random process-lifetime capability.

use std::fmt::Write as _;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::Duration;

use muxdock_core::manager::RunRef;
use muxdock_core::manager_workspace::ManagerId;
use serde::{Deserialize, Serialize};

const DESCRIPTOR_NAME: &str = "orchestrator-session-host.json";
const MAX_LINE: usize = 64 * 1024;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionHostRequest {
    pub manager_id: ManagerId,
    pub run: RunRef,
    pub registry_root: PathBuf,
    pub catalog_path: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionHostResponse {
    pub accepted: bool,
    pub session_id: Option<String>,
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
pub struct SessionHostCall {
    pub request: SessionHostRequest,
    pub response: Sender<SessionHostResponse>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Descriptor {
    version: u32,
    pid: u32,
    port: u16,
    token: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct WireRequest {
    token: String,
    request: SessionHostRequest,
}

#[derive(Debug)]
pub struct SessionHost {
    descriptor: PathBuf,
    token: String,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl SessionHost {
    /// Start the desktop-owned loopback listener. The caller polls the returned
    /// receiver from the GUI update loop, where session creation is safe.
    pub fn start() -> Result<(Self, Receiver<SessionHostCall>), String> {
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .map_err(|e| format!("session host bind failed: {e}"))?;
        listener
            .set_nonblocking(true)
            .map_err(|e| format!("session host nonblocking failed: {e}"))?;
        let port = listener
            .local_addr()
            .map_err(|e| format!("session host address unavailable: {e}"))?
            .port();
        let mut bytes = [0_u8; 32];
        getrandom::fill(&mut bytes).map_err(|e| format!("session host key failed: {e}"))?;
        let mut token = String::with_capacity(bytes.len() * 2);
        for byte in bytes {
            let _ = write!(token, "{byte:02x}");
        }
        let descriptor = crate::paths::data_dir()
            .ok_or_else(|| "MuxDock data directory unavailable".to_owned())?
            .join(DESCRIPTOR_NAME);
        if let Some(parent) = descriptor.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("session host directory failed: {e}"))?;
        }
        if descriptor.exists() {
            let active = fs::read(&descriptor)
                .ok()
                .and_then(|bytes| serde_json::from_slice::<Descriptor>(&bytes).ok())
                .is_some_and(|existing| {
                    TcpStream::connect_timeout(
                        &std::net::SocketAddr::from((std::net::Ipv4Addr::LOCALHOST, existing.port)),
                        Duration::from_millis(200),
                    )
                    .is_ok()
                });
            if active {
                return Err("another MuxDock session host is already active".into());
            }
            fs::remove_file(&descriptor)
                .map_err(|e| format!("stale session host descriptor cannot be removed: {e}"))?;
        }
        let descriptor_value = Descriptor {
            version: 1,
            pid: std::process::id(),
            port,
            token: token.clone(),
        };
        let temp = descriptor.with_extension(format!("tmp-{}", std::process::id()));
        let encoded = serde_json::to_vec(&descriptor_value)
            .map_err(|e| format!("session host descriptor failed: {e}"))?;
        fs::write(&temp, encoded)
            .map_err(|e| format!("session host descriptor write failed: {e}"))?;
        fs::rename(&temp, &descriptor)
            .map_err(|e| format!("session host descriptor install failed: {e}"))?;

        let (sender, receiver) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_thread = Arc::clone(&stop);
        let token_thread = token.clone();
        let thread = thread::Builder::new()
            .name("muxdock-session-host".into())
            .spawn(move || accept_loop(listener, token_thread, sender, stop_thread))
            .map_err(|e| format!("session host thread failed: {e}"))?;
        Ok((
            Self {
                descriptor,
                token,
                stop,
                thread: Some(thread),
            },
            receiver,
        ))
    }
}

impl Drop for SessionHost {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Ok(bytes) = fs::read(&self.descriptor)
            && serde_json::from_slice::<Descriptor>(&bytes)
                .is_ok_and(|d| d.token == self.token && d.pid == std::process::id())
        {
            let _ = fs::remove_file(&self.descriptor);
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[allow(clippy::needless_pass_by_value)]
fn accept_loop(
    listener: TcpListener,
    token: String,
    sender: Sender<SessionHostCall>,
    stop: Arc<AtomicBool>,
) {
    while !stop.load(Ordering::Acquire) {
        match listener.accept() {
            Ok((stream, _)) => handle_connection(stream, &token, &sender),
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(20));
            }
            Err(_) => break,
        }
    }
}

fn handle_connection(mut stream: TcpStream, token: &str, sender: &Sender<SessionHostCall>) {
    let _ = stream.set_read_timeout(Some(CONNECT_TIMEOUT));
    let _ = stream.set_write_timeout(Some(CONNECT_TIMEOUT));
    let mut line = String::new();
    let read = {
        let mut reader = BufReader::new(&stream);
        reader.read_line(&mut line)
    };
    if read.is_err() || line.len() > MAX_LINE {
        let _ = stream.shutdown(Shutdown::Both);
        return;
    }
    let Ok(wire) = serde_json::from_str::<WireRequest>(line.trim_end()) else {
        let _ = write_response(
            &mut stream,
            &SessionHostResponse {
                accepted: false,
                session_id: None,
                error: Some("invalid_request".into()),
            },
        );
        return;
    };
    if wire.token != token {
        let _ = write_response(
            &mut stream,
            &SessionHostResponse {
                accepted: false,
                session_id: None,
                error: Some("unauthorized".into()),
            },
        );
        return;
    }
    let (response, receiver) = mpsc::channel();
    if sender
        .send(SessionHostCall {
            request: wire.request,
            response,
        })
        .is_err()
    {
        let _ = write_response(
            &mut stream,
            &SessionHostResponse {
                accepted: false,
                session_id: None,
                error: Some("session_host_unavailable".into()),
            },
        );
        return;
    }
    let response = receiver
        .recv_timeout(CONNECT_TIMEOUT)
        .unwrap_or_else(|_| SessionHostResponse {
            accepted: false,
            session_id: None,
            error: Some("session_host_timeout".into()),
        });
    let _ = write_response(&mut stream, &response);
}

fn write_response(stream: &mut TcpStream, response: &SessionHostResponse) -> std::io::Result<()> {
    serde_json::to_writer(&mut *stream, &response)?;
    stream.write_all(b"\n")?;
    stream.flush()
}

/// Ask the currently running desktop MuxDock to create the requested session.
/// A missing or stale descriptor is explicit unavailable state; this function
/// never falls back to starting a process in the web host.
pub fn request(request: SessionHostRequest) -> Result<SessionHostResponse, String> {
    let descriptor = crate::paths::data_dir()
        .ok_or_else(|| "session_host_unavailable".to_owned())?
        .join(DESCRIPTOR_NAME);
    let bytes = fs::read(&descriptor).map_err(|_| "session_host_unavailable".to_owned())?;
    let descriptor: Descriptor =
        serde_json::from_slice(&bytes).map_err(|_| "session_host_unavailable".to_owned())?;
    if descriptor.version != 1 || descriptor.pid == 0 || descriptor.port == 0 {
        return Err("session_host_unavailable".into());
    }
    let mut stream = TcpStream::connect_timeout(
        &std::net::SocketAddr::from((std::net::Ipv4Addr::LOCALHOST, descriptor.port)),
        CONNECT_TIMEOUT,
    )
    .map_err(|_| "session_host_unavailable".to_owned())?;
    stream
        .set_read_timeout(Some(CONNECT_TIMEOUT))
        .map_err(|_| "session_host_unavailable".to_owned())?;
    stream
        .set_write_timeout(Some(CONNECT_TIMEOUT))
        .map_err(|_| "session_host_unavailable".to_owned())?;
    serde_json::to_writer(
        &mut stream,
        &WireRequest {
            token: descriptor.token,
            request,
        },
    )
    .map_err(|_| "session_host_unavailable".to_owned())?;
    stream
        .write_all(b"\n")
        .and_then(|()| stream.flush())
        .map_err(|_| "session_host_unavailable".to_owned())?;
    let mut line = String::new();
    BufReader::new(stream)
        .read_line(&mut line)
        .map_err(|_| "session_host_unavailable".to_owned())?;
    serde_json::from_str(&line).map_err(|_| "session_host_unavailable".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn descriptor_name_is_stable() {
        assert_eq!(DESCRIPTOR_NAME, "orchestrator-session-host.json");
    }
}
