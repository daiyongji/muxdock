#![allow(clippy::panic, clippy::unwrap_used, clippy::too_many_lines)]

use futures_util::{SinkExt, StreamExt};
use muxdock_broker::{config::BrokerConfig, server};
use muxdock_project_proto::{
    PROJECT_PROTOCOL_VERSION,
    crypto::{ChannelContext, KeyPair, SealedFrame, SecureChannel, host_id, random_secret},
    relay::{ClientToRelay, RelayToClient},
};
use std::{io, net::SocketAddr, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::oneshot,
    task::JoinHandle,
    time::timeout,
};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream, connect_async,
    tungstenite::{self, Message, client::IntoClientRequest},
};

const WAIT: Duration = Duration::from_secs(5);
type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

struct Broker {
    address: SocketAddr,
    task: JoinHandle<io::Result<()>>,
    shutdown: Option<oneshot::Sender<()>>,
}
impl Broker {
    async fn start() -> Self {
        Self::start_with(|_| {}).await
    }
    async fn start_with(configure: impl FnOnce(&mut BrokerConfig)) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let mut config = BrokerConfig::default();
        config.server.listen = address;
        config.server.public_ws_url = format!("ws://{address}/ws");
        configure(&mut config);
        let (shutdown, wait_shutdown) = oneshot::channel();
        let task = tokio::spawn(server::serve_with_shutdown(listener, config, async move {
            let _ = wait_shutdown.await;
        }));
        Self {
            address,
            task,
            shutdown: Some(shutdown),
        }
    }
    async fn socket(&self) -> Socket {
        timeout(
            WAIT,
            connect_async(format!("ws://{}/projects/v1/ws", self.address)),
        )
        .await
        .unwrap()
        .unwrap()
        .0
    }
    /// Open a project socket as if a trusted proxy forwarded `source`.
    async fn socket_from(&self, source: &str) -> Result<Socket, tungstenite::Error> {
        let mut request = format!("ws://{}/projects/v1/ws", self.address)
            .into_client_request()
            .unwrap();
        request
            .headers_mut()
            .insert("x-forwarded-for", source.parse().unwrap());
        timeout(WAIT, connect_async(request))
            .await
            .unwrap()
            .map(|(socket, _)| socket)
    }
    async fn finish(mut self) {
        self.shutdown.take().unwrap().send(()).unwrap();
        timeout(WAIT, &mut self.task)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
    }
    async fn get(&self, path: &str) -> String {
        let mut socket = TcpStream::connect(self.address).await.unwrap();
        let request = format!(
            "GET {path} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n",
            self.address
        );
        socket.write_all(request.as_bytes()).await.unwrap();
        let mut bytes = Vec::new();
        timeout(WAIT, socket.take(1024 * 1024).read_to_end(&mut bytes))
            .await
            .unwrap()
            .unwrap();
        String::from_utf8(bytes).unwrap()
    }
}
impl Drop for Broker {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn send(socket: &mut Socket, message: &ClientToRelay) {
    timeout(
        WAIT,
        socket.send(Message::Text(
            serde_json::to_string(message).unwrap().into(),
        )),
    )
    .await
    .unwrap()
    .unwrap();
}
async fn receive(socket: &mut Socket) -> RelayToClient {
    loop {
        match timeout(WAIT, socket.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap()
        {
            Message::Text(text) => return serde_json::from_str(&text).unwrap(),
            Message::Ping(bytes) => socket.send(Message::Pong(bytes)).await.unwrap(),
            message => panic!("expected relay JSON, received {message:?}"),
        }
    }
}
async fn closed(socket: &mut Socket) {
    match timeout(WAIT, socket.next()).await.unwrap() {
        Some(Ok(Message::Close(_)) | Err(_)) | None => {}
        message => panic!("expected disconnected socket, received {message:?}"),
    }
}
async fn register(broker: &Broker, key: &KeyPair) -> Socket {
    let mut socket = broker.socket().await;
    send(
        &mut socket,
        &ClientToRelay::HostHello {
            version: PROJECT_PROTOCOL_VERSION,
            public_key: key.public_key_hex(),
        },
    )
    .await;
    let RelayToClient::Challenge {
        ephemeral_public_key,
        challenge,
    } = receive(&mut socket).await
    else {
        panic!("missing relay challenge");
    };
    let proof = key.prove_host(&ephemeral_public_key, &challenge).unwrap();
    send(&mut socket, &ClientToRelay::HostProof { proof }).await;
    assert_eq!(
        receive(&mut socket).await,
        RelayToClient::HostReady {
            host_id: host_id(&key.public_key_hex()).unwrap()
        }
    );
    socket
}
async fn join(
    broker: &Broker,
    host_key: &KeyPair,
    host: &mut Socket,
    peer_key: &KeyPair,
) -> (Socket, ChannelContext) {
    let mut peer = broker.socket().await;
    let peer_nonce = random_secret().unwrap();
    send(
        &mut peer,
        &ClientToRelay::Join {
            version: PROJECT_PROTOCOL_VERSION,
            host_id: host_id(&host_key.public_key_hex()).unwrap(),
            device_public_key: peer_key.public_key_hex(),
            peer_nonce: peer_nonce.clone(),
        },
    )
    .await;
    // Deliberately let the Host answer before the peer reads its first message.
    // The relay must queue PeerReady first, even with an immediate HostHello.
    let RelayToClient::PeerJoined {
        connection_id,
        device_public_key,
        peer_nonce: forwarded_nonce,
    } = receive(host).await
    else {
        panic!("missing peer joined");
    };
    assert_eq!(device_public_key, peer_key.public_key_hex());
    assert_eq!(forwarded_nonce, peer_nonce);
    let context = ChannelContext {
        connection_id,
        peer_nonce,
        host_nonce: random_secret().unwrap(),
    };
    send(
        host,
        &ClientToRelay::ToPeerHello {
            connection_id: context.connection_id.clone(),
            host_nonce: context.host_nonce.clone(),
        },
    )
    .await;
    assert_eq!(
        receive(&mut peer).await,
        RelayToClient::PeerReady {
            connection_id: context.connection_id.clone()
        }
    );
    assert_eq!(
        receive(&mut peer).await,
        RelayToClient::HostHello {
            host_nonce: context.host_nonce.clone()
        }
    );
    (peer, context)
}
fn opaque_frame() -> SealedFrame {
    SealedFrame {
        seq: 0,
        nonce: "opaque-nonce".into(),
        ciphertext: "opaque-ciphertext".into(),
    }
}

#[tokio::test]
async fn invalid_proof_or_version_cannot_claim_or_replace_a_host() {
    let broker = Broker::start().await;
    let key = KeyPair::generate().unwrap();
    let impostor = KeyPair::generate().unwrap();
    let mut host = register(&broker, &key).await;
    let mut attacker = broker.socket().await;
    send(
        &mut attacker,
        &ClientToRelay::HostHello {
            version: PROJECT_PROTOCOL_VERSION,
            public_key: key.public_key_hex(),
        },
    )
    .await;
    let RelayToClient::Challenge {
        ephemeral_public_key,
        challenge,
    } = receive(&mut attacker).await
    else {
        panic!("missing challenge");
    };
    let wrong_proof = impostor
        .prove_host(&ephemeral_public_key, &challenge)
        .unwrap();
    send(
        &mut attacker,
        &ClientToRelay::HostProof { proof: wrong_proof },
    )
    .await;
    assert!(matches!(
        receive(&mut attacker).await,
        RelayToClient::Error { .. }
    ));
    closed(&mut attacker).await;
    for message in [
        ClientToRelay::HostHello {
            version: PROJECT_PROTOCOL_VERSION + 1,
            public_key: key.public_key_hex(),
        },
        ClientToRelay::Join {
            version: PROJECT_PROTOCOL_VERSION + 1,
            host_id: host_id(&key.public_key_hex()).unwrap(),
            device_public_key: impostor.public_key_hex(),
            peer_nonce: random_secret().unwrap(),
        },
    ] {
        let mut wrong_version = broker.socket().await;
        send(&mut wrong_version, &message).await;
        assert!(matches!(
            receive(&mut wrong_version).await,
            RelayToClient::Error { .. }
        ));
        closed(&mut wrong_version).await;
    }
    send(&mut host, &ClientToRelay::Ping).await;
    assert_eq!(receive(&mut host).await, RelayToClient::Pong);
    let (_peer, _) = join(&broker, &key, &mut host, &impostor).await;
    broker.finish().await;
}

#[tokio::test]
async fn peer_ready_precedes_host_hello_and_encrypted_frames_route_to_exact_peer() {
    let broker = Broker::start().await;
    let host_key = KeyPair::generate().unwrap();
    let peer_key = KeyPair::generate().unwrap();
    let mut host = register(&broker, &host_key).await;
    let (mut peer, context) = join(&broker, &host_key, &mut host, &peer_key).await;
    let mut host_channel =
        SecureChannel::new_host(&host_key, &peer_key.public_key_hex(), &context).unwrap();
    let mut peer_channel =
        SecureChannel::new_peer(&peer_key, &host_key.public_key_hex(), &context).unwrap();
    let request = peer_channel.seal(b"private project request").unwrap();
    send(
        &mut peer,
        &ClientToRelay::ToHost {
            frame: request.clone(),
        },
    )
    .await;
    assert_eq!(
        receive(&mut host).await,
        RelayToClient::FromPeer {
            connection_id: context.connection_id.clone(),
            frame: request.clone()
        }
    );
    assert_eq!(
        host_channel.open(&request).unwrap().as_slice(),
        b"private project request"
    );
    let response = host_channel.seal(b"private terminal output").unwrap();
    send(
        &mut host,
        &ClientToRelay::ToPeer {
            connection_id: context.connection_id,
            frame: response.clone(),
        },
    )
    .await;
    assert_eq!(
        receive(&mut peer).await,
        RelayToClient::FromHost {
            frame: response.clone()
        }
    );
    assert_eq!(
        peer_channel.open(&response).unwrap().as_slice(),
        b"private terminal output"
    );
    broker.finish().await;
}

#[tokio::test]
async fn hosts_cannot_address_other_hosts_peers_and_peer_impersonation_closes_only_the_peer() {
    let broker = Broker::start().await;
    let a_key = KeyPair::generate().unwrap();
    let b_key = KeyPair::generate().unwrap();
    let peer_key = KeyPair::generate().unwrap();
    let mut host_a = register(&broker, &a_key).await;
    let mut host_b = register(&broker, &b_key).await;
    let (mut peer_b, context) = join(&broker, &b_key, &mut host_b, &peer_key).await;
    send(
        &mut host_a,
        &ClientToRelay::ToPeer {
            connection_id: context.connection_id.clone(),
            frame: opaque_frame(),
        },
    )
    .await;
    send(
        &mut host_a,
        &ClientToRelay::DisconnectPeer {
            connection_id: context.connection_id.clone(),
        },
    )
    .await;
    // This same-socket pong is a processing barrier for both unauthorized targets.
    send(&mut host_a, &ClientToRelay::Ping).await;
    assert_eq!(receive(&mut host_a).await, RelayToClient::Pong);
    send(&mut peer_b, &ClientToRelay::Ping).await;
    assert_eq!(receive(&mut peer_b).await, RelayToClient::Pong);
    send(
        &mut peer_b,
        &ClientToRelay::ToPeer {
            connection_id: context.connection_id.clone(),
            frame: opaque_frame(),
        },
    )
    .await;
    closed(&mut peer_b).await;
    assert_eq!(
        receive(&mut host_b).await,
        RelayToClient::PeerLeft {
            connection_id: context.connection_id
        }
    );
    send(&mut host_b, &ClientToRelay::Ping).await;
    assert_eq!(receive(&mut host_b).await, RelayToClient::Pong);
    broker.finish().await;
}

#[tokio::test]
async fn replacing_host_disconnects_old_peers_and_stale_cleanup_preserves_new_host() {
    let broker = Broker::start().await;
    let key = KeyPair::generate().unwrap();
    let device = KeyPair::generate().unwrap();
    let mut old = register(&broker, &key).await;
    let (mut old_peer, _) = join(&broker, &key, &mut old, &device).await;
    let mut replacement = register(&broker, &key).await;
    // Join while the old connection is still tearing down to exercise generation checks.
    let (mut current_peer, context) = join(&broker, &key, &mut replacement, &device).await;
    closed(&mut old).await;
    closed(&mut old_peer).await;
    send(
        &mut current_peer,
        &ClientToRelay::ToHost {
            frame: opaque_frame(),
        },
    )
    .await;
    assert_eq!(
        receive(&mut replacement).await,
        RelayToClient::FromPeer {
            connection_id: context.connection_id,
            frame: opaque_frame()
        }
    );
    let (_another_peer, _) = join(
        &broker,
        &key,
        &mut replacement,
        &KeyPair::generate().unwrap(),
    )
    .await;
    broker.finish().await;
}

#[tokio::test]
async fn host_revocation_releases_peer_slot_without_disrupting_other_connections() {
    let broker = Broker::start().await;
    let host_key = KeyPair::generate().unwrap();
    let peer_key = KeyPair::generate().unwrap();
    let mut host = register(&broker, &host_key).await;
    let mut peers = Vec::new();
    for _ in 0..32 {
        peers.push(join(&broker, &host_key, &mut host, &peer_key).await);
    }
    let mut over_limit = broker.socket().await;
    send(
        &mut over_limit,
        &ClientToRelay::Join {
            version: PROJECT_PROTOCOL_VERSION,
            host_id: host_id(&host_key.public_key_hex()).unwrap(),
            device_public_key: peer_key.public_key_hex(),
            peer_nonce: random_secret().unwrap(),
        },
    )
    .await;
    assert!(matches!(
        receive(&mut over_limit).await,
        RelayToClient::Error { .. }
    ));
    closed(&mut over_limit).await;
    let (mut revoked, context) = peers.remove(7);
    send(
        &mut host,
        &ClientToRelay::DisconnectPeer {
            connection_id: context.connection_id.clone(),
        },
    )
    .await;
    closed(&mut revoked).await;
    assert_eq!(
        receive(&mut host).await,
        RelayToClient::PeerLeft {
            connection_id: context.connection_id
        }
    );
    let (_replacement, _) = join(&broker, &host_key, &mut host, &peer_key).await;
    send(&mut peers[0].0, &ClientToRelay::Ping).await;
    assert_eq!(receive(&mut peers[0].0).await, RelayToClient::Pong);
    broker.finish().await;
}

#[tokio::test]
async fn project_static_assets_have_strict_csp_and_never_reflect_invitation_queries() {
    let broker = Broker::start().await;
    let secret_marker = random_secret().unwrap();
    for path in [
        format!("/projects?invite={secret_marker}"),
        "/projects/app.js".into(),
        "/projects/crypto.js".into(),
        "/projects/style.css".into(),
    ] {
        let response = broker.get(&path).await;
        let (headers, body) = response.split_once("\r\n\r\n").unwrap();
        let headers = headers.to_ascii_lowercase();
        assert!(headers.starts_with("http/1.1 200"));
        assert!(headers.contains("cache-control: no-store"));
        assert!(headers.contains("referrer-policy: no-referrer"));
        assert!(headers.contains("x-content-type-options: nosniff"));
        assert!(headers.contains("default-src 'none'"));
        assert!(headers.contains("script-src 'self'"));
        assert!(headers.contains("frame-ancestors 'none'"));
        assert!(!headers.contains("unsafe-inline") && !headers.contains("unsafe-eval"));
        assert!(!body.contains(&secret_marker));
    }
    broker.finish().await;
}

#[tokio::test]
async fn flooding_peer_cannot_disconnect_authoritative_host_during_cleanup() {
    let broker = Broker::start().await;
    let host_key = KeyPair::generate().unwrap();
    let mut host = register(&broker, &host_key).await;
    let (mut peer, _) = join(&broker, &host_key, &mut host, &KeyPair::generate().unwrap()).await;
    let frame = SealedFrame {
        seq: 0,
        nonce: "opaque".into(),
        ciphertext: "A".repeat(256 * 1024),
    };
    let message = Message::Text(
        serde_json::to_string(&ClientToRelay::ToHost { frame })
            .unwrap()
            .into(),
    );
    // Temporarily leave the Host receiver unread. The relay must drop this
    // flooding peer, including its PeerLeft cleanup, without closing the Host.
    for _ in 0..128 {
        if !matches!(timeout(WAIT, peer.send(message.clone())).await, Ok(Ok(()))) {
            break;
        }
    }
    send(&mut host, &ClientToRelay::Ping).await;
    loop {
        match receive(&mut host).await {
            RelayToClient::Pong => break,
            RelayToClient::FromPeer { .. } | RelayToClient::PeerLeft { .. } => {}
            message => panic!("unexpected Host flood response: {message:?}"),
        }
    }
    broker.finish().await;
}

#[tokio::test]
async fn peer_directory_is_host_scoped_tracks_revocation_and_rejects_peer_queries() {
    let broker = Broker::start().await;
    let host_key = KeyPair::generate().unwrap();
    let mut host = register(&broker, &host_key).await;
    let (mut peer, context) =
        join(&broker, &host_key, &mut host, &KeyPair::generate().unwrap()).await;
    let other_key = KeyPair::generate().unwrap();
    let mut other_host = register(&broker, &other_key).await;
    send(&mut other_host, &ClientToRelay::ListPeers).await;
    assert_eq!(
        receive(&mut other_host).await,
        RelayToClient::PeerList {
            connection_ids: Vec::new()
        }
    );
    send(&mut host, &ClientToRelay::ListPeers).await;
    assert_eq!(
        receive(&mut host).await,
        RelayToClient::PeerList {
            connection_ids: vec![context.connection_id.clone()]
        }
    );
    send(&mut peer, &ClientToRelay::ListPeers).await;
    closed(&mut peer).await;
    assert_eq!(
        receive(&mut host).await,
        RelayToClient::PeerLeft {
            connection_id: context.connection_id
        }
    );
    send(&mut host, &ClientToRelay::ListPeers).await;
    assert_eq!(
        receive(&mut host).await,
        RelayToClient::PeerList {
            connection_ids: Vec::new()
        }
    );
    broker.finish().await;
}

#[tokio::test]
async fn large_encrypted_host_payload_crosses_real_relay_as_bounded_chunks() {
    use muxdock_project_proto::{
        RELAY_FRAME_MAX_BYTES,
        framing::{BoundedFrameAssembler, FrameChunk, split_frame},
    };
    let broker = Broker::start().await;
    let host_key = KeyPair::generate().unwrap();
    let peer_key = KeyPair::generate().unwrap();
    let mut host = register(&broker, &host_key).await;
    let (mut peer, context) = join(&broker, &host_key, &mut host, &peer_key).await;
    let mut host_channel =
        SecureChannel::new_host(&host_key, &peer_key.public_key_hex(), &context).unwrap();
    let mut peer_channel =
        SecureChannel::new_peer(&peer_key, &host_key.public_key_hex(), &context).unwrap();
    let plaintext = vec![b'x'; 2 * 1024 * 1024];
    let frame = host_channel.seal(&plaintext).unwrap();
    assert!(frame.ciphertext.len() > RELAY_FRAME_MAX_BYTES);
    let reading = tokio::spawn(async move {
        let mut assembler = BoundedFrameAssembler::new();
        loop {
            let RelayToClient::FromHostChunk {
                seq,
                nonce,
                total_len,
                offset,
                chunk,
            } = receive(&mut peer).await
            else {
                panic!("expected encrypted fragment");
            };
            if let Some(frame) = assembler
                .push(FrameChunk {
                    seq,
                    nonce,
                    total_len,
                    offset,
                    chunk,
                })
                .unwrap()
            {
                return peer_channel.open(&frame).unwrap();
            }
        }
    });
    for piece in split_frame(&frame).unwrap() {
        let message = ClientToRelay::ToPeerChunk {
            connection_id: context.connection_id.clone(),
            seq: piece.seq,
            nonce: piece.nonce,
            total_len: piece.total_len,
            offset: piece.offset,
            chunk: piece.chunk,
        };
        assert!(serde_json::to_vec(&message).unwrap().len() < RELAY_FRAME_MAX_BYTES);
        send(&mut host, &message).await;
    }
    let decrypted = timeout(WAIT, reading).await.unwrap().unwrap();
    assert_eq!(decrypted.as_slice(), plaintext.as_slice());
    broker.finish().await;
}

#[tokio::test]
async fn legacy_and_project_websockets_share_the_configured_global_connection_limit() {
    let broker = Broker::start_with(|config| {
        config.limits.max_connections = 3;
        config.limits.max_rooms = 1;
        config.limits.max_joiners_per_room = 1;
    })
    .await;
    let legacy_url = format!("ws://{}/ws", broker.address);
    let (legacy_a, _) = connect_async(&legacy_url).await.unwrap();
    let (legacy_b, _) = connect_async(&legacy_url).await.unwrap();
    let mut host = register(&broker, &KeyPair::generate().unwrap()).await;
    let project_url = format!("ws://{}/projects/v1/ws", broker.address);
    let rejected = connect_async(&project_url).await;
    assert!(
        matches!(rejected, Err(tokio_tungstenite::tungstenite::Error::Http(response)) if response.status().as_u16() == 503)
    );
    drop(legacy_a);
    let released = timeout(WAIT, async {
        loop {
            if let Ok((socket, _)) = connect_async(&project_url).await {
                break socket;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    drop(released);
    drop(legacy_b);
    send(&mut host, &ClientToRelay::Ping).await;
    assert_eq!(receive(&mut host).await, RelayToClient::Pong);
    broker.finish().await;
}

#[tokio::test]
async fn a_window_of_full_upload_chunks_crosses_the_real_relay_to_the_host() {
    use muxdock_project_proto::{
        api::{Command, Request},
        upload::{UPLOAD_CHUNK_MAX_BYTES, decode_chunk, encode_chunk},
    };
    let broker = Broker::start().await;
    let host_key = KeyPair::generate().unwrap();
    let peer_key = KeyPair::generate().unwrap();
    let mut host = register(&broker, &host_key).await;
    let (mut peer, context) = join(&broker, &host_key, &mut host, &peer_key).await;
    let mut host_channel =
        SecureChannel::new_host(&host_key, &peer_key.public_key_hex(), &context).unwrap();
    let mut peer_channel =
        SecureChannel::new_peer(&peer_key, &host_key.public_key_hex(), &context).unwrap();
    // The desktop keeps four chunks in flight (muxdock-project-client WINDOW).
    for index in 0..4_u8 {
        let request = Request {
            id: random_secret().unwrap(),
            command: Command::UploadChunk {
                upload_id: "upload-1".into(),
                offset: u64::from(index) * UPLOAD_CHUNK_MAX_BYTES as u64,
                data: encode_chunk(&vec![index; UPLOAD_CHUNK_MAX_BYTES]),
            },
        };
        let frame = peer_channel
            .seal(&serde_json::to_vec(&request).unwrap())
            .unwrap();
        send(&mut peer, &ClientToRelay::ToHost { frame }).await;
    }
    for index in 0..4_u8 {
        let RelayToClient::FromPeer {
            connection_id,
            frame,
        } = receive(&mut host).await
        else {
            panic!("expected the peer's upload chunk");
        };
        assert_eq!(connection_id, context.connection_id);
        let request: Request = serde_json::from_slice(&host_channel.open(&frame).unwrap()).unwrap();
        let Command::UploadChunk { data, .. } = request.command else {
            panic!("expected an upload chunk");
        };
        assert_eq!(
            decode_chunk(&data).unwrap(),
            vec![index; UPLOAD_CHUNK_MAX_BYTES]
        );
    }
    // The uploader is still connected afterwards.
    let reply = host_channel.seal(b"ok").unwrap();
    send(
        &mut host,
        &ClientToRelay::ToPeer {
            connection_id: context.connection_id,
            frame: reply.clone(),
        },
    )
    .await;
    assert_eq!(
        receive(&mut peer).await,
        RelayToClient::FromHost { frame: reply }
    );
    broker.finish().await;
}

#[tokio::test]
async fn one_forwarded_source_cannot_hold_every_handshake_slot() {
    let broker = Broker::start_with(|config| config.server.trust_proxy_headers = true).await;
    // SOURCE_HANDSHAKE_LIMIT: sockets that never say hello keep their slots.
    let mut idle = Vec::new();
    for _ in 0..4 {
        idle.push(broker.socket_from("203.0.113.7").await.unwrap());
    }
    match broker.socket_from("203.0.113.7").await {
        Err(tungstenite::Error::Http(response)) => assert_eq!(response.status().as_u16(), 429),
        Ok(_) => panic!("a fifth unfinished handshake from one source must be refused"),
        Err(error) => panic!("expected HTTP 429, got {error}"),
    }
    let other = broker.socket_from("198.51.100.9").await.unwrap();

    for mut socket in idle {
        socket.close(None).await.unwrap();
    }
    let retried = timeout(WAIT, async {
        loop {
            if let Ok(socket) = broker.socket_from("203.0.113.7").await {
                return socket;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap();
    drop((other, retried));
    broker.finish().await;
}
