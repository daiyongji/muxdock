//! Native asynchronous client for the account-free shared-project Host.
//!
//! Dropping all handles only disconnects this viewer. It never stops Host-owned
//! sessions. Timed-out mutations are not automatically retried: the outcome may
//! be unknown, so reconnect and refresh using the original operation ID.

use futures_util::{SinkExt, StreamExt};
use muxdock_project_proto::{
    PROJECT_PROTOCOL_VERSION, RELAY_FRAME_MAX_BYTES,
    api::{ApiError, ApiResult, Command, ErrorCode, Event, HostMessage, Request},
    crypto::{ChannelContext, KeyPair, SecureChannel, host_id, hybrid_nonce, random_secret},
    framing::{BoundedFrameAssembler, FrameChunk},
    invite::{ProjectInvite, validate_broker_url},
    relay::{ClientToRelay, RelayToClient},
};
use std::{collections::HashMap, time::Duration};
use tokio::{
    net::TcpStream,
    sync::{mpsc, oneshot},
    time::{Instant, interval, timeout},
};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream, connect_async_with_config,
    tungstenite::{Message, protocol::WebSocketConfig},
};
use zeroize::Zeroizing;

pub mod upload;

const MAX_PENDING_REQUESTS: usize = 64;
const COMMAND_CAPACITY: usize = 64;
// Leave space for keys, clicks and other commands even with many busy tabs.
const MOTION_HEADROOM: usize = 8;
type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// A transport failure drops the sender: the outcome is then unknown.
pub enum TerminalReply {
    Busy,
    Host(Result<(), ApiError>),
}

pub type TerminalResponse = oneshot::Receiver<TerminalReply>;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum TerminalTraffic {
    Motion,
    Ordered,
}

enum Reply {
    Api(oneshot::Sender<Result<ApiResult, ApiError>>),
    Terminal(TerminalTraffic, oneshot::Sender<TerminalReply>),
}

impl Reply {
    fn is_closed(&self) -> bool {
        match self {
            Self::Api(tx) => tx.is_closed(),
            Self::Terminal(_, tx) => tx.is_closed(),
        }
    }

    fn admit(self, pending: usize) -> Option<Self> {
        let limit = if matches!(self, Self::Terminal(TerminalTraffic::Motion, _)) {
            MAX_PENDING_REQUESTS - MOTION_HEADROOM
        } else {
            MAX_PENDING_REQUESTS
        };
        if pending < limit {
            return Some(self);
        }
        match self {
            Self::Api(tx) => {
                let _ = tx.send(Err(unavailable("too many pending project requests")));
            }
            Self::Terminal(_, tx) => {
                let _ = tx.send(TerminalReply::Busy);
            }
        }
        None
    }

    fn answered(self, result: Result<ApiResult, ApiError>) {
        match self {
            Self::Api(tx) => {
                let _ = tx.send(result);
            }
            Self::Terminal(_, tx) => {
                let _ = tx.send(TerminalReply::Host(result.map(|_| ())));
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct ClientOptions {
    pub handshake_timeout: Duration,
    pub request_timeout: Duration,
    pub io_timeout: Duration,
    pub event_capacity: usize,
    /// How often the client pings the relay.
    pub heartbeat_interval: Duration,
    /// Silence after which the connection counts as dead. A network change
    /// can leave the socket half-open: sends still succeed while nothing
    /// arrives, so only missing replies reveal it (ADR-0230).
    pub liveness_timeout: Duration,
}

impl Default for ClientOptions {
    fn default() -> Self {
        Self {
            handshake_timeout: Duration::from_secs(15),
            request_timeout: Duration::from_secs(30),
            io_timeout: Duration::from_secs(10),
            event_capacity: 128,
            heartbeat_interval: Duration::from_secs(20),
            liveness_timeout: Duration::from_secs(45),
        }
    }
}

/// The event receiver closing means a reconnect and fresh attachment are required.
pub struct ClientConnection {
    pub handle: ClientHandle,
    pub events: mpsc::Receiver<Event>,
}

/// Cloneable command handle. The worker exits after the last handle is dropped.
#[derive(Clone)]
pub struct ClientHandle {
    sender: mpsc::Sender<Work>,
    request_timeout: Duration,
    connection_id: String,
}

enum Work {
    Request { request: Request, reply: Reply },
    Close,
}

impl ClientHandle {
    /// Relay routing ID captured by this connection's handshake, never API output.
    #[must_use]
    pub fn connection_id(&self) -> &str {
        &self.connection_id
    }
    /// Queue a command without blocking a GUI/input thread. A full queue fails
    /// immediately so terminal keystrokes cannot accumulate behind backpressure.
    /// # Errors
    /// Returns validation, random-source, closed-channel or full-queue errors.
    pub fn try_request(
        &self,
        command: Command,
    ) -> Result<oneshot::Receiver<Result<ApiResult, ApiError>>, ApiError> {
        let (reply, receiver) = oneshot::channel();
        self.try_submit(command, Reply::Api(reply))?;
        Ok(receiver)
    }

    /// Keep local overload distinct from a Host refusal or a lost reply.
    /// # Errors
    /// Returns an error before sending if validation or queue admission fails.
    pub fn try_terminal(
        &self,
        command: Command,
        traffic: TerminalTraffic,
    ) -> Result<TerminalResponse, ApiError> {
        let (reply, receiver) = oneshot::channel();
        self.try_submit(command, Reply::Terminal(traffic, reply))?;
        Ok(receiver)
    }

    fn try_submit(&self, command: Command, reply: Reply) -> Result<(), ApiError> {
        let request = Request {
            id: random_secret().map_err(|_| unavailable("request randomness unavailable"))?,
            command,
        };
        request.validate()?;
        let permit = self
            .sender
            .try_reserve()
            .map_err(|_| unavailable("project connection is closed or busy"))?;
        if matches!(reply, Reply::Terminal(TerminalTraffic::Motion, _))
            && self.sender.capacity() < MOTION_HEADROOM
        {
            return Err(unavailable("project connection is busy"));
        }
        permit.send(Work::Request { request, reply });
        Ok(())
    }
    /// Send one command and correlate only this locally generated request ID.
    /// # Errors
    /// Returns Host API errors, local validation errors or Unavailable on timeout.
    /// Timeout is ambiguous: a mutation may already have committed on the Host.
    pub async fn request(&self, command: Command) -> Result<ApiResult, ApiError> {
        let id = random_secret().map_err(|_| unavailable("request randomness unavailable"))?;
        let request = Request { id, command };
        request.validate()?;
        let (reply, receiver) = oneshot::channel();
        timeout(self.request_timeout, async {
            self.sender
                .send(Work::Request {
                    request,
                    reply: Reply::Api(reply),
                })
                .await
                .map_err(|_| unavailable("shared project connection closed"))?;
            receiver
                .await
                .map_err(|_| unavailable("shared project connection closed"))?
        })
        .await
        .map_err(|_| {
            unavailable("request timed out; outcome may be unknown, refresh before retrying")
        })?
    }

    /// Queue a command behind earlier ones, waiting for queue space, and
    /// return its pending reply. Commands queued one after another reach the
    /// Host in that order, so a caller can keep several in flight.
    /// # Errors
    /// Returns validation, random-source, closed-connection or timeout errors.
    pub async fn enqueue(
        &self,
        command: Command,
    ) -> Result<oneshot::Receiver<Result<ApiResult, ApiError>>, ApiError> {
        let id = random_secret().map_err(|_| unavailable("request randomness unavailable"))?;
        let request = Request { id, command };
        request.validate()?;
        let (reply, receiver) = oneshot::channel();
        timeout(
            self.request_timeout,
            self.sender.send(Work::Request {
                request,
                reply: Reply::Api(reply),
            }),
        )
        .await
        .map_err(|_| unavailable("shared project connection is busy"))?
        .map_err(|_| unavailable("shared project connection closed"))?;
        Ok(receiver)
    }

    /// Disconnect this viewer without issuing session lifecycle commands.
    pub async fn close(&self) {
        let _ = self.sender.send(Work::Close).await;
    }

    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.sender.is_closed()
    }
}

/// Connect with an invite's pinned Host identity. Membership is a separate
/// `JoinProject` or `Reconnect` command once the encrypted channel is established.
/// # Errors
/// Rejects invalid invites, transport errors and malformed/timed-out handshakes.
pub async fn connect(
    invite: &ProjectInvite,
    device: &KeyPair,
) -> Result<ClientConnection, ApiError> {
    invite
        .validate()
        .map_err(|_| invalid("invalid project invitation"))?;
    connect_endpoint(
        &invite.broker_url,
        &invite.host_public_key,
        device,
        ClientOptions::default(),
    )
    .await
}

/// Connect to a pinned Host for project membership or administrator authentication.
/// # Errors
/// Rejects invalid endpoints, transport errors and malformed/timed-out handshakes.
pub async fn connect_endpoint(
    broker_url: &str,
    host_public_key: &str,
    device: &KeyPair,
    options: ClientOptions,
) -> Result<ClientConnection, ApiError> {
    validate_broker_url(broker_url).map_err(|_| invalid("invalid relay endpoint"))?;
    let host_id = host_id(host_public_key).map_err(|_| invalid("invalid Host public key"))?;
    if options.event_capacity == 0 || options.event_capacity > 1024 {
        return Err(invalid("invalid event queue capacity"));
    }
    // The desktop dependency graph enables both AWS-LC and ring. Install an
    // explicit provider before the first WSS connection; preserve an existing one.
    // AWS-LC offers hybrid X25519MLKEM768 first (ADR-0270).
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let (socket, channel, connection_id) = timeout(
        options.handshake_timeout,
        establish(broker_url, host_public_key, host_id, device),
    )
    .await
    .map_err(|_| unavailable("project handshake timed out"))??;
    let (sender, commands) = mpsc::channel(COMMAND_CAPACITY);
    let (event_sender, events) = mpsc::channel(options.event_capacity);
    let handle = ClientHandle {
        sender,
        request_timeout: options.request_timeout,
        connection_id,
    };
    tokio::spawn(run(
        socket,
        channel,
        commands,
        event_sender,
        Liveness {
            io_timeout: options.io_timeout,
            heartbeat_interval: options.heartbeat_interval,
            silence_limit: options.liveness_timeout,
        },
    ));
    Ok(ClientConnection { handle, events })
}

async fn establish(
    broker_url: &str,
    host_public_key: &str,
    host_id: String,
    device: &KeyPair,
) -> Result<(Socket, SecureChannel, String), ApiError> {
    let config = WebSocketConfig::default()
        .max_message_size(Some(RELAY_FRAME_MAX_BYTES))
        .max_frame_size(Some(RELAY_FRAME_MAX_BYTES));
    let (mut socket, _) = connect_async_with_config(broker_url, Some(config), false)
        .await
        .map_err(|_| unavailable("could not connect to project relay"))?;
    // A tagged nonce asks the Host for the hybrid post-quantum upgrade (ADR-0271).
    let peer_nonce = hybrid_nonce().map_err(|_| unavailable("handshake randomness unavailable"))?;
    let join = ClientToRelay::Join {
        version: PROJECT_PROTOCOL_VERSION,
        host_id,
        device_public_key: device.public_key_hex(),
        peer_nonce: peer_nonce.clone(),
    };
    send(&mut socket, &join).await?;
    let RelayToClient::PeerReady { connection_id } = receive(&mut socket).await? else {
        return Err(unavailable("relay did not establish the project route"));
    };
    let RelayToClient::HostHello { host_nonce } = receive(&mut socket).await? else {
        return Err(unavailable("Host did not establish the encrypted channel"));
    };
    let context = ChannelContext {
        connection_id,
        peer_nonce,
        host_nonce,
    };
    let mut channel = SecureChannel::new_peer(device, host_public_key, &context)
        .map_err(|_| unavailable("invalid project channel handshake"))?;
    if context.hybrid() {
        let RelayToClient::FromHost { frame } = receive(&mut socket).await? else {
            return Err(unavailable("Host did not start the post-quantum upgrade"));
        };
        let answer = channel
            .accept_hybrid_offer(&frame)
            .map_err(|_| unavailable("invalid post-quantum upgrade from the Host"))?;
        send(&mut socket, &ClientToRelay::ToHost { frame: answer }).await?;
    }
    Ok((socket, channel, context.connection_id))
}

async fn send(socket: &mut Socket, message: &ClientToRelay) -> Result<(), ApiError> {
    let encoded =
        serde_json::to_string(message).map_err(|_| invalid("unable to encode project message"))?;
    if encoded.len() > RELAY_FRAME_MAX_BYTES {
        return Err(invalid("project message exceeds size limit"));
    }
    socket
        .send(Message::Text(encoded.into()))
        .await
        .map_err(|_| unavailable("project transport send failed"))
}

async fn receive(socket: &mut Socket) -> Result<RelayToClient, ApiError> {
    loop {
        match socket.next().await {
            Some(Ok(Message::Text(text))) if text.len() <= RELAY_FRAME_MAX_BYTES => {
                return serde_json::from_str(&text)
                    .map_err(|_| unavailable("invalid project relay message"));
            }
            Some(Ok(Message::Ping(bytes))) => socket
                .send(Message::Pong(bytes))
                .await
                .map_err(|_| unavailable("project transport send failed"))?,
            Some(Ok(Message::Pong(_))) => {}
            _ => return Err(unavailable("shared project connection closed")),
        }
    }
}

struct Liveness {
    io_timeout: Duration,
    heartbeat_interval: Duration,
    silence_limit: Duration,
}

async fn run(
    mut socket: Socket,
    mut channel: SecureChannel,
    mut commands: mpsc::Receiver<Work>,
    events: mpsc::Sender<Event>,
    liveness: Liveness,
) {
    let io_timeout = liveness.io_timeout;
    let mut pending = HashMap::<String, Reply>::new();
    let mut assembler = BoundedFrameAssembler::new();
    let mut heartbeat = interval(liveness.heartbeat_interval);
    heartbeat.tick().await;
    // Every relay message, the heartbeat's pong included, proves the path is
    // alive. Sends alone prove nothing on a half-open socket.
    let mut last_inbound = Instant::now();
    let failure = loop {
        pending.retain(|_, reply| !reply.is_closed());
        let result = tokio::select! {
            work = commands.recv() => match work {
                Some(Work::Request { request, reply }) => submit(&mut socket, &mut channel, &mut pending, request, reply, io_timeout).await,
                Some(Work::Close) | None => break unavailable("shared project client disconnected"),
            },
            incoming = receive(&mut socket) => match incoming {
                Ok(message) => {
                    last_inbound = Instant::now();
                    dispatch(message, &mut channel, &mut assembler, &mut pending, &events)
                }
                Err(error) => Err(error),
            },
            _ = heartbeat.tick() => if last_inbound.elapsed() > liveness.silence_limit {
                Err(unavailable("shared project connection went silent"))
            } else {
                timeout(io_timeout, send(&mut socket, &ClientToRelay::Ping)).await.unwrap_or_else(|_| Err(unavailable("project transport send timed out")))
            },
            () = events.closed() => break unavailable("shared project event receiver closed"),
        };
        if let Err(error) = result {
            break error;
        }
    };
    assembler.clear();
    for (_, reply) in pending {
        if let Reply::Api(tx) = reply {
            let _ = tx.send(Err(failure.clone()));
        }
    }
    let _ = timeout(io_timeout, socket.close(None)).await;
}

async fn submit(
    socket: &mut Socket,
    channel: &mut SecureChannel,
    pending: &mut HashMap<String, Reply>,
    request: Request,
    reply: Reply,
    io_timeout: Duration,
) -> Result<(), ApiError> {
    if reply.is_closed() {
        return Ok(());
    }
    let Some(reply) = reply.admit(pending.len()) else {
        return Ok(());
    };
    let id = request.id.clone();
    let plaintext = Zeroizing::new(
        serde_json::to_vec(&request).map_err(|_| invalid("unable to encode project command"))?,
    );
    let frame = channel
        .seal(&plaintext)
        .map_err(|_| invalid("unable to encrypt project command"))?;
    pending.insert(id, reply);
    timeout(io_timeout, send(socket, &ClientToRelay::ToHost { frame }))
        .await
        .map_err(|_| unavailable("project transport send timed out"))?
}

fn dispatch(
    message: RelayToClient,
    channel: &mut SecureChannel,
    assembler: &mut BoundedFrameAssembler,
    pending: &mut HashMap<String, Reply>,
    events: &mpsc::Sender<Event>,
) -> Result<(), ApiError> {
    let frame = match message {
        RelayToClient::FromHost { frame } => {
            if assembler.is_pending() {
                return Err(unavailable("interleaved project frame fragments"));
            }
            frame
        }
        RelayToClient::FromHostChunk {
            seq,
            nonce,
            total_len,
            offset,
            chunk,
        } => {
            let Some(frame) = assembler
                .push(FrameChunk {
                    seq,
                    nonce,
                    total_len,
                    offset,
                    chunk,
                })
                .map_err(|_| unavailable("invalid project frame fragments"))?
            else {
                return Ok(());
            };
            frame
        }
        RelayToClient::Pong => return Ok(()),
        RelayToClient::Error { .. } => {
            return Err(unavailable("project relay rejected the connection"));
        }
        _ => return Err(unavailable("unexpected project relay message")),
    };
    let plaintext = channel
        .open(&frame)
        .map_err(|_| unavailable("project frame authentication failed"))?;
    let message: HostMessage = serde_json::from_slice(&plaintext)
        .map_err(|_| unavailable("invalid encrypted Host message"))?;
    match message {
        HostMessage::Response { response } => {
            if let Some(reply) = pending.remove(&response.id) {
                reply.answered(response.result);
            }
        }
        HostMessage::Event { event } => events.try_send(event).map_err(|_| {
            unavailable("project event stream requires reconnect and fresh attachment")
        })?,
    }
    Ok(())
}

fn unavailable(message: &str) -> ApiError {
    ApiError {
        code: ErrorCode::Unavailable,
        message: message.into(),
    }
}
fn invalid(message: &str) -> ApiError {
    ApiError {
        code: ErrorCode::InvalidRequest,
        message: message.into(),
    }
}

#[cfg(test)]
mod tests;
