//! Isolated account-free project relay. Only authenticated endpoints see content.

use std::{collections::HashMap, net::SocketAddr, sync::Arc, time::Duration};

use crate::{
    budget::{RelayMemoryBudget, RelayMemoryReservation},
    source::{SourceCounter, SourcePermit, source_key},
};
use axum::{
    Router,
    extract::{
        ConnectInfo, State, WebSocketUpgrade,
        ws::{Message, WebSocket},
    },
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    routing::get,
};
use futures_util::{SinkExt, StreamExt};
use muxdock_project_proto::{
    PROJECT_PROTOCOL_VERSION, RELAY_FRAME_MAX_BYTES,
    crypto::{HostChallenge, host_id, random_secret},
    framing::{CIPHERTEXT_CHUNK_MAX_BYTES, CIPHERTEXT_MAX_ENCODED_BYTES},
    relay::{ClientToRelay, RelayToClient},
};
use tokio::sync::{Mutex, OwnedSemaphorePermit, Semaphore, mpsc, watch};

const CONNECTION_LIMIT: usize = 128;
const HANDSHAKE_LIMIT: usize = 32;
/// Sockets one source (an IPv4 address or an IPv6 /64) may hold, so one
/// client cannot take every slot. Loopback is not capped (ADR-0253).
const SOURCE_CONNECTION_LIMIT: usize = 16;
/// Unfinished handshakes one source may hold. A handshake that never sends
/// its hello keeps a slot for `HANDSHAKE_TIMEOUT`; without this cap a few
/// idle sockets from one client would lock every Host and peer out.
const SOURCE_HANDSHAKE_LIMIT: usize = 4;
const PEER_LIMIT: usize = 32;
const QUEUE_FRAMES: usize = 32;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const IDLE_TIMEOUT: Duration = Duration::from_secs(60);
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);

struct Queued {
    text: String,
    _budget: RelayMemoryReservation,
}

#[derive(Clone)]
struct Sender {
    tx: mpsc::Sender<Queued>,
    close: watch::Sender<bool>,
    budget: Arc<RelayMemoryBudget>,
}

impl Sender {
    fn send(&self, message: &RelayToClient) -> bool {
        let sent = self.try_send(message);
        if !sent {
            self.disconnect();
        }
        sent
    }

    fn try_send(&self, message: &RelayToClient) -> bool {
        let Ok(text) = serde_json::to_string(message) else {
            return false;
        };
        if text.len() > RELAY_FRAME_MAX_BYTES {
            return false;
        }
        let Some(permit) = self.budget.try_reserve(text.len()) else {
            return false;
        };
        self.tx
            .try_send(Queued {
                text,
                _budget: permit,
            })
            .is_ok()
    }

    fn disconnect(&self) {
        let _ = self.close.send(true);
    }
}

struct Host {
    generation: String,
    sender: Sender,
    peers: HashMap<String, Sender>,
}

struct Relay {
    hosts: Mutex<HashMap<String, Host>>,
    connections: Arc<Semaphore>,
    shared_connections: Arc<Semaphore>,
    handshakes: Arc<Semaphore>,
    source_connections: Arc<SourceCounter>,
    source_handshakes: Arc<SourceCounter>,
    trust_proxy_headers: bool,
    budget: Arc<RelayMemoryBudget>,
    shutdown: watch::Receiver<bool>,
}

enum Binding {
    Host {
        id: String,
        generation: String,
    },
    Peer {
        host: String,
        generation: String,
        id: String,
    },
}

/// Project v1 gets its own endpoint; existing Live Share v9 remains unchanged.
pub fn router(
    shutdown: watch::Receiver<bool>,
    shared_connections: Arc<Semaphore>,
    budget: Arc<RelayMemoryBudget>,
    trust_proxy_headers: bool,
) -> Router {
    let relay = Arc::new(Relay {
        hosts: Mutex::new(HashMap::new()),
        connections: Arc::new(Semaphore::new(CONNECTION_LIMIT)),
        shared_connections,
        handshakes: Arc::new(Semaphore::new(HANDSHAKE_LIMIT)),
        source_connections: SourceCounter::new(SOURCE_CONNECTION_LIMIT),
        source_handshakes: SourceCounter::new(SOURCE_HANDSHAKE_LIMIT),
        trust_proxy_headers,
        budget,
        shutdown,
    });
    Router::new()
        .route("/projects/v1/ws", get(upgrade))
        .route("/projects", get(index))
        .route("/projects/", get(index))
        .route("/projects/app.js", get(app_script))
        .route("/projects/crypto.js", get(crypto_script))
        .route("/projects/mlkem.js", get(mlkem_script))
        .route("/projects/style.css", get(stylesheet))
        .with_state(relay)
}

fn asset(content_type: &'static str, body: &'static str) -> impl IntoResponse {
    (
        [
            (axum::http::header::CONTENT_TYPE, content_type),
            (axum::http::header::CACHE_CONTROL, "no-store"),
            (axum::http::header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (axum::http::header::REFERRER_POLICY, "no-referrer"),
            (
                axum::http::header::CONTENT_SECURITY_POLICY,
                "default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self' wss: ws://127.0.0.1:* ws://localhost:*; img-src 'self'; base-uri 'none'; frame-ancestors 'none'; form-action 'none'",
            ),
        ],
        body,
    )
}
async fn index() -> impl IntoResponse {
    asset(
        "text/html; charset=utf-8",
        include_str!("../../muxdock-project-client/web/index.html"),
    )
}
async fn app_script() -> impl IntoResponse {
    asset(
        "text/javascript; charset=utf-8",
        include_str!("../../muxdock-project-client/web/app.js"),
    )
}
async fn crypto_script() -> impl IntoResponse {
    asset(
        "text/javascript; charset=utf-8",
        include_str!("../../muxdock-project-client/web/crypto.js"),
    )
}
async fn mlkem_script() -> impl IntoResponse {
    asset(
        "text/javascript; charset=utf-8",
        include_str!("../../muxdock-project-client/web/mlkem.js"),
    )
}
async fn stylesheet() -> impl IntoResponse {
    asset(
        "text/css; charset=utf-8",
        include_str!("../../muxdock-project-client/web/style.css"),
    )
}

async fn upgrade(
    State(relay): State<Arc<Relay>>,
    ConnectInfo(peer_address): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> impl IntoResponse {
    let source = source_key(peer_address.ip(), &headers, relay.trust_proxy_headers);
    let Some(source_connection) = relay.source_connections.try_acquire(source) else {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    };
    let Some(source_handshake) = relay.source_handshakes.try_acquire(source) else {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    };
    let Ok(connection) = Arc::clone(&relay.connections).try_acquire_owned() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let Ok(shared_connection) = Arc::clone(&relay.shared_connections).try_acquire_owned() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let Ok(handshake) = Arc::clone(&relay.handshakes).try_acquire_owned() else {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    };
    if *relay.shutdown.borrow() {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    ws.max_message_size(RELAY_FRAME_MAX_BYTES)
        .max_frame_size(RELAY_FRAME_MAX_BYTES)
        .on_upgrade(move |socket| {
            connection_loop(
                relay,
                socket,
                (connection, shared_connection, source_connection),
                (handshake, source_handshake),
            )
        })
        .into_response()
}

async fn receive(socket: &mut WebSocket) -> Result<ClientToRelay, ()> {
    match tokio::time::timeout(HANDSHAKE_TIMEOUT, socket.recv()).await {
        Ok(Some(Ok(Message::Text(text)))) if text.len() <= 4096 => {
            serde_json::from_str(&text).map_err(|_| ())
        }
        _ => Err(()),
    }
}

async fn direct(socket: &mut WebSocket, message: &RelayToClient) -> Result<(), ()> {
    let text = serde_json::to_string(message).map_err(|_| ())?;
    tokio::time::timeout(WRITE_TIMEOUT, socket.send(Message::Text(text.into())))
        .await
        .map_err(|_| ())?
        .map_err(|_| ())
}

async fn authenticate(
    relay: &Relay,
    socket: &mut WebSocket,
    sender: Sender,
) -> Result<Binding, ()> {
    match receive(socket).await? {
        ClientToRelay::HostHello {
            public_key,
            version,
        } if version == PROJECT_PROTOCOL_VERSION => {
            let challenge = HostChallenge::generate().map_err(|_| ())?;
            direct(
                socket,
                &RelayToClient::Challenge {
                    ephemeral_public_key: challenge.ephemeral_public_key.clone(),
                    challenge: challenge.challenge.clone(),
                },
            )
            .await?;
            let ClientToRelay::HostProof { proof } = receive(socket).await? else {
                return Err(());
            };
            challenge.verify(&public_key, &proof).map_err(|_| ())?;
            let id = host_id(&public_key).map_err(|_| ())?;
            let generation = random_secret().map_err(|_| ())?;
            let mut hosts = relay.hosts.lock().await;
            if let Some(old) = hosts.remove(&id) {
                old.sender.disconnect();
                for peer in old.peers.values() {
                    peer.disconnect();
                }
            }
            if !sender.send(&RelayToClient::HostReady {
                host_id: id.clone(),
            }) {
                return Err(());
            }
            hosts.insert(
                id.clone(),
                Host {
                    generation: generation.clone(),
                    sender,
                    peers: HashMap::new(),
                },
            );
            drop(hosts);
            Ok(Binding::Host { id, generation })
        }
        ClientToRelay::Join {
            host_id: host,
            device_public_key,
            peer_nonce,
            version,
        } if version == PROJECT_PROTOCOL_VERSION => {
            // Validate canonical peer identity and nonce before exposing them to a Host.
            host_id(&device_public_key).map_err(|_| ())?;
            if peer_nonce.len() != 64 || !peer_nonce.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                return Err(());
            }
            let id = random_secret().map_err(|_| ())?;
            let mut hosts = relay.hosts.lock().await;
            let generation = register_peer(
                hosts.get_mut(&host).ok_or(())?,
                &id,
                sender,
                device_public_key,
                peer_nonce,
            )?;
            drop(hosts);
            Ok(Binding::Peer {
                host,
                generation,
                id,
            })
        }
        _ => Err(()),
    }
}

fn register_peer(
    host: &mut Host,
    id: &str,
    sender: Sender,
    public_key: String,
    peer_nonce: String,
) -> Result<String, ()> {
    if host.peers.len() >= PEER_LIMIT {
        return Err(());
    }
    if !sender.send(&RelayToClient::PeerReady {
        connection_id: id.into(),
    }) {
        return Err(());
    }
    host.peers.insert(id.into(), sender);
    if !host.sender.try_send(&RelayToClient::PeerJoined {
        connection_id: id.into(),
        device_public_key: public_key,
        peer_nonce,
    }) {
        if let Some(peer) = host.peers.remove(id) {
            peer.disconnect();
        }
        return Err(());
    }
    Ok(host.generation.clone())
}

async fn relay_message(
    relay: &Relay,
    binding: &Binding,
    message: ClientToRelay,
    own: &Sender,
) -> bool {
    let mut hosts = relay.hosts.lock().await;
    let accepted = match binding {
        Binding::Host { id, generation } => hosts
            .get_mut(id)
            .filter(|host| host.generation == *generation)
            .is_some_and(|host| host_message(host, message, own)),
        Binding::Peer {
            host,
            generation,
            id,
        } => {
            if let ClientToRelay::ToHost { frame } = message {
                hosts
                    .get(host)
                    .filter(|host| host.generation == *generation)
                    .is_some_and(|host| {
                        frame.ciphertext.len() <= 512 * 1024
                            && host.peers.contains_key(id)
                            && host.sender.try_send(&RelayToClient::FromPeer {
                                connection_id: id.clone(),
                                frame,
                            })
                    })
            } else {
                false
            }
        }
    };
    drop(hosts);
    accepted
}

/// Heartbeats are tiny out-of-band replies, never retained behind peer traffic.
/// One bounded socket write avoids both queue-slot and global-byte starvation;
/// it cannot advance or reorder an authenticated peer data sequence.
async fn inbound_message<S>(
    relay: &Relay,
    binding: &Binding,
    message: ClientToRelay,
    own: &Sender,
    sink: &mut S,
) -> bool
where
    S: futures_util::Sink<Message> + Unpin,
{
    if matches!(message, ClientToRelay::Ping) {
        return matches!(
            tokio::time::timeout(
                WRITE_TIMEOUT,
                sink.send(Message::Text(r#"{"type":"pong"}"#.into())),
            )
            .await,
            Ok(Ok(()))
        );
    }
    relay_message(relay, binding, message, own).await
}

fn host_message(host: &mut Host, message: ClientToRelay, own: &Sender) -> bool {
    match message {
        ClientToRelay::ToPeerHello {
            connection_id,
            host_nonce,
        } => {
            if host_nonce.len() != 64 || !host_nonce.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                return false;
            }
            if let Some(peer) = host.peers.get(&connection_id) {
                peer.send(&RelayToClient::HostHello { host_nonce });
            }
            true
        }
        ClientToRelay::ToPeer {
            connection_id,
            frame,
        } => {
            if let Some(peer) = host.peers.get(&connection_id) {
                peer.send(&RelayToClient::FromHost { frame });
            }
            true
        }
        ClientToRelay::DisconnectPeer { connection_id } => {
            if let Some(peer) = host.peers.remove(&connection_id) {
                peer.disconnect();
            }
            true
        }
        ClientToRelay::ToPeerChunk {
            connection_id,
            seq,
            nonce,
            total_len,
            offset,
            chunk,
        } => forward_chunk(
            host,
            &connection_id,
            muxdock_project_proto::framing::FrameChunk {
                seq,
                nonce,
                total_len,
                offset,
                chunk,
            },
        ),
        ClientToRelay::ListPeers => {
            let mut connection_ids: Vec<_> = host.peers.keys().cloned().collect();
            connection_ids.sort();
            own.try_send(&RelayToClient::PeerList { connection_ids });
            true
        }
        _ => false,
    }
}

fn forward_chunk(
    host: &Host,
    connection: &str,
    frame: muxdock_project_proto::framing::FrameChunk,
) -> bool {
    let muxdock_project_proto::framing::FrameChunk {
        seq,
        nonce,
        total_len,
        offset,
        chunk,
    } = frame;
    if chunk.is_empty()
        || chunk.len() > CIPHERTEXT_CHUNK_MAX_BYTES
        || !chunk.is_ascii()
        || nonce.len() != 16
        || total_len == 0
        || !usize::try_from(total_len).is_ok_and(|total| total <= CIPHERTEXT_MAX_ENCODED_BYTES)
        || u32::try_from(chunk.len())
            .ok()
            .and_then(|len| offset.checked_add(len))
            .is_none_or(|end| end > total_len)
    {
        return false;
    }
    if let Some(peer) = host.peers.get(connection) {
        peer.send(&RelayToClient::FromHostChunk {
            seq,
            nonce,
            total_len,
            offset,
            chunk,
        });
    }
    true
}

async fn remove(relay: &Relay, binding: &Binding) {
    let mut hosts = relay.hosts.lock().await;
    match binding {
        Binding::Host { id, generation } => {
            if hosts
                .get(id)
                .is_some_and(|host| host.generation == *generation)
                && let Some(host) = hosts.remove(id)
            {
                for peer in host.peers.values() {
                    peer.disconnect();
                }
            }
        }
        Binding::Peer {
            host,
            generation,
            id,
        } => {
            if let Some(host) = hosts
                .get_mut(host)
                .filter(|host| host.generation == *generation)
            {
                host.peers.remove(id);
                host.sender.try_send(&RelayToClient::PeerLeft {
                    connection_id: id.clone(),
                });
            }
        }
    }
}

async fn connection_loop(
    relay: Arc<Relay>,
    mut socket: WebSocket,
    _connection: (OwnedSemaphorePermit, OwnedSemaphorePermit, SourcePermit),
    handshake: (OwnedSemaphorePermit, SourcePermit),
) {
    let (tx, mut rx) = mpsc::channel::<Queued>(QUEUE_FRAMES);
    let (close_tx, mut close) = watch::channel(false);
    let sender = Sender {
        tx,
        close: close_tx,
        budget: Arc::clone(&relay.budget),
    };
    let Ok(binding) = authenticate(&relay, &mut socket, sender.clone()).await else {
        let _ = direct(
            &mut socket,
            &RelayToClient::Error {
                code: "join_failed".into(),
                message: "Host unavailable or invalid handshake".into(),
            },
        )
        .await;
        return;
    };
    drop(handshake);
    let mut shutdown = relay.shutdown.clone();
    let (mut sink, mut source) = socket.split();
    loop {
        tokio::select! {
            _ = shutdown.changed() => break,
            _ = close.changed() => break,
            outbound = rx.recv() => {
                let Some(outbound) = outbound else { break };
                if !matches!(tokio::time::timeout(WRITE_TIMEOUT, sink.send(Message::Text(outbound.text.into()))).await, Ok(Ok(()))) { break; }
            }
            inbound = tokio::time::timeout(IDLE_TIMEOUT, source.next()) => {
                match inbound {
                    Ok(Some(Ok(Message::Text(text)))) if text.len() <= RELAY_FRAME_MAX_BYTES => {
                        let Ok(message) = serde_json::from_str::<ClientToRelay>(&text) else { break };
                        if !inbound_message(&relay, &binding, message, &sender, &mut sink).await { break; }
                    }
                    Ok(Some(Ok(Message::Ping(bytes)))) => {
                        if !matches!(tokio::time::timeout(WRITE_TIMEOUT, sink.send(Message::Pong(bytes))).await, Ok(Ok(()))) { break; }
                    }
                    Ok(Some(Ok(Message::Pong(_)))) => {},
                    _ => break,
                }
            }
        }
    }
    drop(sender);
    remove(&relay, &binding).await;
    let _ = tokio::time::timeout(WRITE_TIMEOUT, sink.close()).await;
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::{
        convert::Infallible,
        pin::Pin,
        task::{Context, Poll},
    };

    #[derive(Default)]
    struct CaptureSink(Vec<Message>);
    impl futures_util::Sink<Message> for CaptureSink {
        type Error = Infallible;
        fn poll_ready(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
            Poll::Ready(Ok(()))
        }
        fn start_send(self: Pin<&mut Self>, message: Message) -> Result<(), Self::Error> {
            self.get_mut().0.push(message);
            Ok(())
        }
        fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
            Poll::Ready(Ok(()))
        }
        fn poll_close(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
            Poll::Ready(Ok(()))
        }
    }

    #[tokio::test]
    async fn protocol_ping_replies_with_full_peer_queue_and_exhausted_global_budget() {
        let budget = Arc::new(RelayMemoryBudget::new(1024));
        let (tx, _rx) = mpsc::channel(1);
        let (close_tx, close_rx) = watch::channel(false);
        let sender = Sender {
            tx,
            close: close_tx,
            budget: Arc::clone(&budget),
        };
        assert!(sender.try_send(&RelayToClient::FromPeer {
            connection_id: "peer".into(),
            frame: muxdock_project_proto::crypto::SealedFrame {
                seq: 0,
                nonce: "opaque".into(),
                ciphertext: "opaque".into()
            },
        }));
        let held = budget.try_reserve(budget.available_bytes()).unwrap();
        assert_eq!(sender.tx.capacity(), 0);
        assert_eq!(budget.available_bytes(), 0);
        assert!(!sender.try_send(&RelayToClient::Pong));
        let (_shutdown_tx, shutdown) = watch::channel(false);
        let relay = Relay {
            hosts: Mutex::new(HashMap::new()),
            connections: Arc::new(Semaphore::new(1)),
            shared_connections: Arc::new(Semaphore::new(1)),
            handshakes: Arc::new(Semaphore::new(1)),
            source_connections: SourceCounter::new(1),
            source_handshakes: SourceCounter::new(1),
            trust_proxy_headers: false,
            budget: Arc::clone(&budget),
            shutdown,
        };
        let binding = Binding::Host {
            id: "host".into(),
            generation: "current".into(),
        };
        let mut sink = CaptureSink::default();
        assert!(inbound_message(&relay, &binding, ClientToRelay::Ping, &sender, &mut sink).await);
        assert_eq!(sink.0.len(), 1);
        assert!(
            matches!(&sink.0[0], Message::Text(text) if serde_json::from_str::<RelayToClient>(text).unwrap() == RelayToClient::Pong)
        );
        assert!(!*close_rx.borrow());
        assert_eq!(sender.tx.capacity(), 0);
        assert_eq!(budget.used_bytes(), 1024);
        drop(held);
    }
}
