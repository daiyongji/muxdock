//! GUI owned Agent Bridge lifecycle.
//!
//! This is the small amount of glue needed by the desktop UI.  The encrypted
//! Broker transport and the command policy remain in [`super::agent_bridge`];
//! this module only owns the local Agent attachment and task lifetime.

#![allow(dead_code)]

#[cfg(test)]
use std::io::Read;
use std::{
    io::{self, Write},
    net::{Shutdown, SocketAddr, TcpStream},
    thread,
    time::Duration,
};

use muxdock_platform::client_executor::ClientExecutorPlanner;
use muxdock_share_proto::{
    ids::JoinToken,
    invite::{BrokerUrlPolicy, Invite},
};
use tokio::io::AsyncReadExt;
use tokio::{sync::watch, task::JoinHandle};
use url::Url;
use zeroize::Zeroizing;

use super::agent_bridge::{ExecutorTransport, HostTransport, serve_mcp_stdio};

/// The lifecycle visible to the desktop Bridge panel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BridgeStatus {
    WaitingForClient,
    Ready,
    Connecting,
    Connected,
    Ended(String),
}

const ENDPOINT_ENV: &str = "MUXDOCK_AGENT_BRIDGE_ENDPOINT";
const TOKEN_ENV: &str = "MUXDOCK_AGENT_BRIDGE_TOKEN";
const ATTACH_ARG: &str = "--agent-bridge-attach";
const ATTACH_MAX_BYTES: usize = 512;
const ATTACH_TIMEOUT: Duration = Duration::from_secs(10);
const BRIDGE_HEARTBEAT_INTERVAL: Duration = Duration::from_millis(500);

/// A Host room owned by the desktop UI.
pub struct HostController {
    invite: Zeroizing<String>,
    endpoint: String,
    token: Zeroizing<String>,
    attachment: std::sync::Arc<std::sync::Mutex<Option<TcpStream>>>,
    status: watch::Receiver<BridgeStatus>,
    stop: Option<watch::Sender<bool>>,
    task: Option<JoinHandle<()>>,
}

impl HostController {
    /// The complete bearer invite, held in a zeroizing wrapper for clipboard
    /// use.  The wrapper's `Debug` implementation is intentionally not used by
    /// the UI or diagnostics.
    #[must_use]
    pub fn invitation_for_clipboard(&self) -> Zeroizing<String> {
        self.invite.clone()
    }

    /// Environment values for the local Agent launch.  They are deliberately
    /// returned only at the final launch boundary and are never part of an
    /// argv, policy file, or status message.
    #[must_use]
    pub fn attachment_environment(&self) -> Vec<(String, String)> {
        vec![
            (ENDPOINT_ENV.to_owned(), self.endpoint.clone()),
            (TOKEN_ENV.to_owned(), self.token.clone().to_string()),
        ]
    }

    #[must_use]
    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }

    #[must_use]
    pub fn status(&self) -> watch::Receiver<BridgeStatus> {
        self.status.clone()
    }

    /// Request shutdown and release the local listener and Broker transport.
    pub async fn stop(mut self) {
        if let Some(sender) = self.stop.take() {
            let _ = sender.send(true);
        }
        shutdown_attachment(&self.attachment);
        if let Some(task) = self.task.take() {
            task.abort();
            let _ = task.await;
        }
    }
}

impl Drop for HostController {
    fn drop(&mut self) {
        if let Some(sender) = self.stop.take() {
            let _ = sender.send(true);
        }
        shutdown_attachment(&self.attachment);
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

/// Open a Host Broker room and a loopback-only authenticated Agent attachment.
pub async fn start_host(broker: Url, policy: BrokerUrlPolicy) -> Result<HostController, String> {
    let (host, invite) = HostTransport::open(broker, policy).await?;
    let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .map_err(|error| format!("Agent Bridge attachment listener failed: {error}"))?;
    let endpoint = listener
        .local_addr()
        .map_err(|error| format!("Agent Bridge attachment address failed: {error}"))?
        .to_string();
    let token = JoinToken::generate()
        .map_err(|_| "could not generate Agent Bridge attachment secret".to_owned())?
        .to_base64url();
    let invite = invite.to_invite_string();
    let (status_tx, status) = watch::channel(BridgeStatus::WaitingForClient);
    let (stop, mut stopped) = watch::channel(false);
    let attachment = std::sync::Arc::new(std::sync::Mutex::new(None));
    let attachment_for_task = attachment.clone();
    let token_for_task = token.clone();
    let task = tokio::spawn(async move {
        let result = host_task(
            listener,
            host,
            token_for_task,
            status_tx.clone(),
            &mut stopped,
            attachment_for_task,
        )
        .await;
        let message = result
            .err()
            .unwrap_or_else(|| "Host Bridge stopped".to_owned());
        let _ = status_tx.send(BridgeStatus::Ended(message));
    });
    Ok(HostController {
        invite: Zeroizing::new(invite.expose_secret().to_owned()),
        endpoint,
        token,
        attachment,
        status,
        stop: Some(stop),
        task: Some(task),
    })
}

async fn host_task(
    listener: tokio::net::TcpListener,
    mut host: HostTransport,
    token: Zeroizing<String>,
    status: watch::Sender<BridgeStatus>,
    stopped: &mut watch::Receiver<bool>,
    attachment: std::sync::Arc<std::sync::Mutex<Option<TcpStream>>>,
) -> Result<(), String> {
    // Bind the Broker-side Client before waiting for the local Agent process.
    // The desktop launches that process after observing Ready; accepting the
    // attachment first would therefore deadlock the two halves of the room.
    let host_session = host.bind_executor().await?;
    let _ = status.send(BridgeStatus::Ready);
    let mut heartbeat = tokio::time::interval(BRIDGE_HEARTBEAT_INTERVAL);
    heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let stream = loop {
        let (mut stream, _) = tokio::select! {
            result = listener.accept() => match result { Ok(value) => value, Err(error) => return Err(error.to_string()) },
            _ = stopped.changed() => return Ok(()),
            _ = heartbeat.tick() => {
                host.send_heartbeat().await?;
                continue;
            }
        };
        let _ = status.send(BridgeStatus::Connecting);
        if authenticate_attachment_async(&mut stream, token.as_bytes())
            .await
            .is_err()
        {
            continue;
        }
        let stream = match stream.into_std() {
            Ok(stream) => stream,
            Err(error) => return Err(error.to_string()),
        };
        stream
            .set_nonblocking(false)
            .map_err(|error| format!("Agent Bridge attachment socket setup failed: {error}"))?;
        let shutdown_stream = stream
            .try_clone()
            .map_err(|error| format!("Agent Bridge attachment socket setup failed: {error}"))?;
        if let Ok(mut slot) = attachment.lock() {
            *slot = Some(shutdown_stream);
        }
        break stream;
    };
    let reader = io::BufReader::new(stream.try_clone().map_err(|error| error.to_string())?);
    let writer = stream;
    let _ = status.send(BridgeStatus::Connected);
    let result = serve_mcp_stdio(
        host,
        Some(host_session),
        format!("desktop-{}", std::process::id()),
        reader,
        writer,
    )
    .await;
    shutdown_attachment(&attachment);
    result
}

async fn authenticate_attachment_async(
    stream: &mut tokio::net::TcpStream,
    expected: &[u8],
) -> Result<(), String> {
    tokio::time::timeout(ATTACH_TIMEOUT, async {
        let mut received = Vec::with_capacity(expected.len());
        loop {
            let byte = stream.read_u8().await.map_err(|error| error.to_string())?;
            if byte == b'\n' {
                break;
            }
            if received.len() >= ATTACH_MAX_BYTES {
                return Err("Agent Bridge attachment secret is too long".to_owned());
            }
            received.push(byte);
        }
        if received == expected {
            Ok(())
        } else {
            Err("Agent Bridge attachment authentication failed".to_owned())
        }
    })
    .await
    .map_err(|_| "Agent Bridge attachment authentication timed out".to_owned())?
}

fn shutdown_attachment(attachment: &std::sync::Arc<std::sync::Mutex<Option<TcpStream>>>) {
    if let Ok(mut slot) = attachment.lock()
        && let Some(stream) = slot.take()
    {
        let _ = stream.shutdown(Shutdown::Both);
    }
}

// `authenticate_attachment` consumes no bytes beyond its newline, allowing
// the exact same stream to be handed to the MCP line reader afterwards.
#[cfg(test)]
fn authenticate_attachment(stream: &mut TcpStream, expected: &[u8]) -> Result<(), String> {
    stream
        .set_read_timeout(Some(ATTACH_TIMEOUT))
        .map_err(|error| error.to_string())?;
    let mut received = Vec::with_capacity(expected.len());
    loop {
        let mut byte = [0_u8; 1];
        stream
            .read_exact(&mut byte)
            .map_err(|error| error.to_string())?;
        if byte[0] == b'\n' {
            break;
        }
        if received.len() >= ATTACH_MAX_BYTES {
            return Err("Agent Bridge attachment secret is too long".to_owned());
        }
        received.push(byte[0]);
    }
    if received != expected {
        return Err("Agent Bridge attachment authentication failed".to_owned());
    }
    Ok(())
}

/// A Client Executor owned by the desktop UI.
pub struct ClientController {
    status: watch::Receiver<BridgeStatus>,
    task: Option<JoinHandle<()>>,
}

impl ClientController {
    #[must_use]
    pub fn status(&self) -> watch::Receiver<BridgeStatus> {
        self.status.clone()
    }

    pub async fn stop(mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
            let _ = task.await;
        }
    }
}

impl Drop for ClientController {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

/// Join an invite and run a Client Executor in the desktop process.
pub async fn start_client(
    invite: Invite,
    planner: ClientExecutorPlanner,
) -> Result<ClientController, String> {
    let (status_tx, status) = watch::channel(BridgeStatus::Connecting);
    let mut transport = ExecutorTransport::join(invite).await?;
    transport
        .send_capabilities(planner.advertisement().clone())
        .await?;
    let _ = status_tx.send(BridgeStatus::Connected);
    let task = tokio::spawn(async move {
        let result = run_executor_loop_after_advertisement(transport, planner).await;
        let message = result
            .err()
            .unwrap_or_else(|| "Executor stopped".to_owned());
        let _ = status_tx.send(BridgeStatus::Ended(message));
    });
    Ok(ClientController {
        status,
        task: Some(task),
    })
}

async fn run_executor_loop_after_advertisement(
    mut transport: ExecutorTransport,
    mut planner: ClientExecutorPlanner,
) -> Result<(), String> {
    loop {
        match transport.receive().await? {
            super::agent_bridge::Incoming::Request(request) => {
                let timeout =
                    Duration::from_millis(request.timeout_ms).min(Duration::from_secs(300));
                let events = match planner.execute(&request, timeout) {
                    Ok(events) => events,
                    Err(error) => vec![planner.failure_event(&request, &error)],
                };
                for event in events {
                    transport.send_event(event).await?;
                }
            }
            super::agent_bridge::Incoming::CapabilityRequest(call) => {
                transport
                    .send_capability_event(
                        muxdock_share_proto::execution::CapabilityEventV1::Started {
                            request_id: call.request_id.clone(),
                            run_id: call.run_id.clone(),
                            operation: call.operation,
                        },
                    )
                    .await?;
                let event = match planner.execute_capability_call(&call) {
                    Ok(event) => event,
                    Err(error) => muxdock_share_proto::execution::CapabilityEventV1::Failed {
                        request_id: call.request_id.clone(),
                        run_id: call.run_id.clone(),
                        operation: call.operation,
                        code: muxdock_share_proto::execution::ExecutionErrorCodeV1::InvalidRequest,
                        message: error.to_string(),
                    },
                };
                transport.send_capability_event(event).await?;
            }
            super::agent_bridge::Incoming::Closed(_) => return Ok(()),
            _ => return Err("Agent Bridge Executor received an unexpected Host payload".to_owned()),
        }
    }
}

/// Run the local Agent attachment proxy (`--agent-bridge-attach`).
pub fn run_attach_cli() -> i32 {
    match run_attach_cli_inner() {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("[agent-bridge-attach] {error}");
            2
        }
    }
}

fn run_attach_cli_inner() -> Result<(), String> {
    let endpoint = std::env::var(ENDPOINT_ENV)
        .map_err(|_| "Agent Bridge attachment endpoint is missing".to_owned())?;
    let token = std::env::var(TOKEN_ENV)
        .map_err(|_| "Agent Bridge attachment secret is missing".to_owned())?;
    let address: SocketAddr = endpoint
        .parse()
        .map_err(|_| "Agent Bridge attachment endpoint is invalid".to_owned())?;
    if !address.ip().is_loopback() {
        return Err("Agent Bridge attachment endpoint is not loopback".to_owned());
    }
    let mut stream = TcpStream::connect_timeout(&address, ATTACH_TIMEOUT)
        .map_err(|error| format!("Agent Bridge attachment failed: {error}"))?;
    stream
        .write_all(token.as_bytes())
        .map_err(|error| error.to_string())?;
    stream.write_all(b"\n").map_err(|error| error.to_string())?;
    let mut to_host = stream.try_clone().map_err(|error| error.to_string())?;
    let control = stream.try_clone().map_err(|error| error.to_string())?;
    let mut from_host = stream;
    let input = thread::spawn(move || {
        let result = io::copy(&mut io::stdin(), &mut to_host);
        // An invite process may be driven by a pipe. Once that pipe reaches
        // EOF, half-close the socket so the Host does not wait for more MCP
        // input while still being able to flush its final response.
        let _ = to_host.shutdown(Shutdown::Write);
        result
    });
    let output = thread::spawn(move || io::copy(&mut from_host, &mut io::stdout()));
    let _ = output.join();
    let _ = control.shutdown(Shutdown::Both);
    // The input worker may be blocked in stdin (for example when the Agent
    // exits after the Host closes). The socket shutdown above releases its
    // write side; do not join a thread whose source is an inherited console.
    drop(input);
    Ok(())
}

/// Whether argv requests the desktop attachment proxy.
#[must_use]
pub fn has_attach_arg(args: &[std::ffi::OsString]) -> bool {
    let mut seen = false;
    for arg in args {
        if arg == ATTACH_ARG {
            if seen {
                return false;
            }
            seen = true;
        } else if arg.as_encoded_bytes().starts_with(b"--agent-bridge-attach") {
            return false;
        }
    }
    seen && args.len() == 1
}

#[cfg(test)]
mod tests {
    #![allow(clippy::panic, clippy::unwrap_used)]

    use super::*;
    use std::io::Read;
    use std::net::TcpListener;

    #[test]
    fn attachment_auth_accepts_exact_secret_without_consuming_mcp_bytes() {
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
        let address = listener.local_addr().unwrap();
        let writer = thread::spawn(move || {
            let mut stream = TcpStream::connect(address).unwrap();
            stream
                .write_all(b"secret\n{\"jsonrpc\":\"2.0\"}\n")
                .unwrap();
        });
        let (mut stream, _) = listener.accept().unwrap();
        authenticate_attachment(&mut stream, b"secret").unwrap();
        let mut rest = Vec::new();
        stream.read_to_end(&mut rest).unwrap();
        // The peer closes after the payload; retaining it guards against an
        // implementation that reads beyond the auth newline.
        assert_eq!(
            rest,
            br#"{"jsonrpc":"2.0"}
"#
        );
        writer.join().unwrap();
    }

    #[test]
    fn attachment_auth_rejects_wrong_secret() {
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
        let address = listener.local_addr().unwrap();
        let writer = thread::spawn(move || {
            let mut stream = TcpStream::connect(address).unwrap();
            stream.write_all(b"wrong\n").unwrap();
        });
        let (mut stream, _) = listener.accept().unwrap();
        assert!(authenticate_attachment(&mut stream, b"secret").is_err());
        writer.join().unwrap();
    }
}
