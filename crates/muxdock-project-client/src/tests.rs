#![allow(clippy::unwrap_used)]

use super::*;
use muxdock_project_proto::{
    api::Response,
    crypto::{HybridHostSecret, offers_hybrid},
};
use tokio::net::TcpListener;
use tokio_tungstenite::accept_async;

type ServerSocket = WebSocketStream<TcpStream>;

#[tokio::test]
async fn websocket_large_response_is_reassembled_without_raising_wire_frame_limit() {
    use muxdock_project_proto::{
        api::{SessionDto, SessionStatus, Tool},
        framing::split_frame,
    };
    let (listener, endpoint, host, public, device) = setup().await;
    let server = tokio::spawn(async move {
        let (mut socket, mut channel) = server_handshake(listener, host).await;
        let request = server_request(&mut socket, &mut channel).await;
        let sessions = (0..1024)
            .map(|index| SessionDto {
                session_id: format!("{index:064x}"),
                project_id: "11".repeat(32),
                owner_id: "22".repeat(32),
                run_id: "33".repeat(32),
                title: "task".repeat(64),
                tool: Tool::Claude,
                status: SessionStatus::Running,
                controller_id: Some("22".repeat(32)),
                controller_connection_id: Some("44".repeat(32)),
                control_generation: 1,
                cols: 120,
                rows: 40,
                created_at_ms: 1,
                native_session_id: Some("native-session".into()),
            })
            .collect();
        let response = HostMessage::Response {
            response: Response {
                id: request.id,
                result: Ok(ApiResult::Sessions { sessions }),
            },
        };
        let frame = channel
            .seal(&serde_json::to_vec(&response).unwrap())
            .unwrap();
        assert!(frame.ciphertext.len() > RELAY_FRAME_MAX_BYTES);
        for piece in split_frame(&frame).unwrap() {
            let envelope = RelayToClient::FromHostChunk {
                seq: piece.seq,
                nonce: piece.nonce,
                total_len: piece.total_len,
                offset: piece.offset,
                chunk: piece.chunk,
            };
            assert!(serde_json::to_vec(&envelope).unwrap().len() < RELAY_FRAME_MAX_BYTES);
            server_send(&mut socket, &envelope).await;
        }
        let _ = socket.next().await;
    });
    let client = connect_endpoint(&endpoint, &public, &device, ClientOptions::default())
        .await
        .unwrap();
    let result = client
        .handle
        .request(Command::ListSessions {
            project_id: "11".repeat(32),
        })
        .await
        .unwrap();
    let ApiResult::Sessions { sessions } = result else {
        unreachable!();
    };
    assert_eq!(sessions.len(), 1024);
    assert_eq!(sessions[1023].session_id, format!("{:064x}", 1023));
    client.handle.close().await;
    timeout(Duration::from_secs(5), server)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn synchronous_input_submission_rejects_full_or_disconnected_queue() {
    let (sender, receiver) = mpsc::channel(1);
    let handle = ClientHandle {
        sender,
        request_timeout: Duration::from_secs(1),
        connection_id: "test-connection".into(),
    };
    let _first_reply = handle.try_request(Command::ListProjects).unwrap();
    assert!(matches!(
        handle.try_request(Command::ListProjects),
        Err(ApiError {
            code: ErrorCode::Unavailable,
            ..
        })
    ));
    drop(receiver);
    assert!(handle.is_closed());
    assert!(matches!(
        handle.try_request(Command::ListProjects),
        Err(ApiError {
            code: ErrorCode::Unavailable,
            ..
        })
    ));
}

async fn server_receive(socket: &mut ServerSocket) -> ClientToRelay {
    loop {
        let message = socket.next().await.unwrap().unwrap();
        if let Message::Text(text) = message {
            let parsed: ClientToRelay = serde_json::from_str(&text).unwrap();
            if parsed == ClientToRelay::Ping {
                server_send(socket, &RelayToClient::Pong).await;
            } else {
                return parsed;
            }
        }
    }
}

async fn server_send(socket: &mut ServerSocket, message: &RelayToClient) {
    socket
        .send(Message::Text(
            serde_json::to_string(message).unwrap().into(),
        ))
        .await
        .unwrap();
}

async fn server_handshake(listener: TcpListener, key: KeyPair) -> (ServerSocket, SecureChannel) {
    let (tcp, _) = listener.accept().await.unwrap();
    let mut socket = accept_async(tcp).await.unwrap();
    let ClientToRelay::Join {
        version,
        host_id: requested_host,
        device_public_key,
        peer_nonce,
    } = server_receive(&mut socket).await
    else {
        unreachable!()
    };
    assert_eq!(version, PROJECT_PROTOCOL_VERSION);
    assert_eq!(requested_host, host_id(&key.public_key_hex()).unwrap());
    // The client always asks for the upgrade; this mock is a pre-upgrade Host
    // (untagged nonce), so the channel stays classical.
    assert!(offers_hybrid(&peer_nonce));
    let context = ChannelContext {
        connection_id: random_secret().unwrap(),
        peer_nonce,
        host_nonce: random_secret().unwrap(),
    };
    server_send(
        &mut socket,
        &RelayToClient::PeerReady {
            connection_id: context.connection_id.clone(),
        },
    )
    .await;
    server_send(
        &mut socket,
        &RelayToClient::HostHello {
            host_nonce: context.host_nonce.clone(),
        },
    )
    .await;
    let channel = SecureChannel::new_host(&key, &device_public_key, &context).unwrap();
    (socket, channel)
}

/// A current Host: tagged nonce, then the hybrid offer right behind its hello.
async fn server_hybrid_handshake(
    listener: TcpListener,
    key: KeyPair,
) -> (ServerSocket, SecureChannel) {
    let (tcp, _) = listener.accept().await.unwrap();
    let mut socket = accept_async(tcp).await.unwrap();
    let ClientToRelay::Join {
        device_public_key,
        peer_nonce,
        ..
    } = server_receive(&mut socket).await
    else {
        unreachable!()
    };
    let context = ChannelContext {
        connection_id: random_secret().unwrap(),
        peer_nonce,
        host_nonce: hybrid_nonce().unwrap(),
    };
    assert!(context.hybrid());
    server_send(
        &mut socket,
        &RelayToClient::PeerReady {
            connection_id: context.connection_id.clone(),
        },
    )
    .await;
    server_send(
        &mut socket,
        &RelayToClient::HostHello {
            host_nonce: context.host_nonce.clone(),
        },
    )
    .await;
    let mut channel = SecureChannel::new_host(&key, &device_public_key, &context).unwrap();
    let secret = HybridHostSecret::generate().unwrap();
    let offer = channel.seal_hybrid_offer(&secret).unwrap();
    server_send(&mut socket, &RelayToClient::FromHost { frame: offer }).await;
    let ClientToRelay::ToHost { frame } = server_receive(&mut socket).await else {
        unreachable!()
    };
    channel.finish_hybrid(&secret, &frame).unwrap();
    (socket, channel)
}

async fn server_request(socket: &mut ServerSocket, channel: &mut SecureChannel) -> Request {
    let ClientToRelay::ToHost { frame } = server_receive(socket).await else {
        unreachable!()
    };
    serde_json::from_slice(&channel.open(&frame).unwrap()).unwrap()
}

async fn server_reply(
    socket: &mut ServerSocket,
    channel: &mut SecureChannel,
    id: String,
    result: ApiResult,
) {
    let payload = HostMessage::Response {
        response: Response {
            id,
            result: Ok(result),
        },
    };
    let frame = channel
        .seal(&serde_json::to_vec(&payload).unwrap())
        .unwrap();
    server_send(socket, &RelayToClient::FromHost { frame }).await;
}

async fn setup() -> (TcpListener, String, KeyPair, String, KeyPair) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("ws://{}/projects/v1/ws", listener.local_addr().unwrap());
    let host = KeyPair::generate().unwrap();
    let public = host.public_key_hex();
    (
        listener,
        endpoint,
        host,
        public,
        KeyPair::generate().unwrap(),
    )
}

#[tokio::test]
async fn motion_leaves_space_for_ordered_paste_and_enter_until_host_replies() {
    fn ordered_input(i: usize) -> Vec<u8> {
        match i {
            0 => b"\x1b[200~hello\x1b[201~".to_vec(),
            1 => vec![b'\r'],
            _ => vec![b'k'],
        }
    }

    let (listener, endpoint, host, public, device) = setup().await;
    let (release, wait) = oneshot::channel();
    let (filled, ready) = oneshot::channel();
    let motion_count = MAX_PENDING_REQUESTS - MOTION_HEADROOM;
    let server = tokio::spawn(async move {
        let (mut socket, mut channel) = server_handshake(listener, host).await;
        let mut ids = Vec::new();
        for _ in 0..motion_count {
            ids.push(server_request(&mut socket, &mut channel).await.id);
        }
        filled.send(()).unwrap();
        for i in 0..MOTION_HEADROOM {
            let req = server_request(&mut socket, &mut channel).await;
            let Command::Input { bytes, .. } = req.command else {
                unreachable!()
            };
            assert_eq!(bytes, ordered_input(i));
            ids.push(req.id);
        }
        wait.await.unwrap();
        for id in ids {
            server_reply(&mut socket, &mut channel, id, ApiResult::Ok).await;
        }
        let last = server_request(&mut socket, &mut channel).await;
        assert!(matches!(last.command, Command::Input { bytes, .. } if bytes == b"after"));
        // Disconnect before the reply. This is an unknown outcome.
    });
    let client = connect_endpoint(&endpoint, &public, &device, ClientOptions::default())
        .await
        .unwrap();
    let submit = |bytes: Vec<u8>, traffic| {
        client
            .handle
            .try_terminal(
                Command::Input {
                    session_id: "11".repeat(32),
                    run_id: "22".repeat(32),
                    control_generation: 1,
                    bytes,
                },
                traffic,
            )
            .unwrap()
    };
    timeout(Duration::from_secs(10), async {
        let mut replies: Vec<_> = (0..motion_count)
            .map(|_| submit(b"\x1b[<35;1;1M".to_vec(), TerminalTraffic::Motion))
            .collect();
        ready.await.unwrap();
        let motion = submit(vec![b'm'], TerminalTraffic::Motion);
        assert!(matches!(motion.await, Ok(TerminalReply::Busy)));
        for i in 0..MOTION_HEADROOM {
            replies.push(submit(ordered_input(i), TerminalTraffic::Ordered));
        }
        let overflow = submit(vec![b'x'], TerminalTraffic::Ordered);
        assert!(matches!(overflow.await, Ok(TerminalReply::Busy)));
        release.send(()).unwrap();
        for reply in replies {
            assert!(matches!(reply.await, Ok(TerminalReply::Host(Ok(())))));
        }
        assert!(
            submit(b"after".to_vec(), TerminalTraffic::Ordered)
                .await
                .is_err()
        );
        server.await.unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn motion_cannot_fill_the_local_command_queue() {
    let (sender, _receiver) = mpsc::channel(COMMAND_CAPACITY);
    let handle = ClientHandle {
        sender,
        request_timeout: Duration::from_secs(1),
        connection_id: "test-connection".into(),
    };
    let mut pending = Vec::new();
    for _ in 0..COMMAND_CAPACITY - MOTION_HEADROOM {
        pending.push(
            handle
                .try_terminal(Command::ListProjects, TerminalTraffic::Motion)
                .unwrap(),
        );
    }
    assert!(
        handle
            .try_terminal(Command::ListProjects, TerminalTraffic::Motion)
            .is_err()
    );
    for _ in 0..MOTION_HEADROOM {
        pending.push(
            handle
                .try_terminal(Command::ListProjects, TerminalTraffic::Ordered)
                .unwrap(),
        );
    }
    assert_eq!(pending.len(), COMMAND_CAPACITY);
}

#[tokio::test]
async fn encrypted_requests_correlate_out_of_order_and_unknown_ids_do_not_take_replies() {
    let (listener, endpoint, host, public, device) = setup().await;
    let server = tokio::spawn(async move {
        let (mut socket, mut channel) = server_handshake(listener, host).await;
        let first = server_request(&mut socket, &mut channel).await;
        let second = server_request(&mut socket, &mut channel).await;
        assert_ne!(first.id, second.id);
        server_reply(
            &mut socket,
            &mut channel,
            "forged-request-id".into(),
            ApiResult::AdminAuthenticated,
        )
        .await;
        for request in [second, first] {
            let response = match request.command {
                Command::ListProjects => ApiResult::Projects {
                    projects: Vec::new(),
                },
                Command::ListSessions { .. } => ApiResult::Sessions {
                    sessions: Vec::new(),
                },
                _ => unreachable!(),
            };
            server_reply(&mut socket, &mut channel, request.id, response).await;
        }
        let event = HostMessage::Event {
            event: Event::CatalogChanged {
                project_id: "project-1".into(),
            },
        };
        let frame = channel.seal(&serde_json::to_vec(&event).unwrap()).unwrap();
        server_send(&mut socket, &RelayToClient::FromHost { frame }).await;
        // A viewer close must only close transport, never send a stop command.
        assert!(matches!(
            socket.next().await,
            Some(Ok(Message::Close(_))) | None
        ));
    });
    let mut client = connect_endpoint(&endpoint, &public, &device, ClientOptions::default())
        .await
        .unwrap();
    let (projects, sessions) = tokio::join!(
        client.handle.request(Command::ListProjects),
        client.handle.request(Command::ListSessions {
            project_id: "project-1".into()
        })
    );
    assert!(matches!(projects.unwrap(), ApiResult::Projects { .. }));
    assert!(matches!(sessions.unwrap(), ApiResult::Sessions { .. }));
    assert!(matches!(
        client.events.recv().await,
        Some(Event::CatalogChanged { .. })
    ));
    client.handle.close().await;
    timeout(Duration::from_secs(3), server)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn timed_out_request_is_not_resubmitted_and_late_reply_cannot_resolve_next_request() {
    let (listener, endpoint, host, public, device) = setup().await;
    let (allow_reply, wait_reply) = oneshot::channel();
    let server = tokio::spawn(async move {
        let (mut socket, mut channel) = server_handshake(listener, host).await;
        let first = server_request(&mut socket, &mut channel).await;
        assert!(matches!(first.command, Command::StopSession { .. }));
        wait_reply.await.unwrap();
        server_reply(&mut socket, &mut channel, first.id, ApiResult::Ok).await;
        let next = server_request(&mut socket, &mut channel).await;
        assert!(matches!(next.command, Command::ListProjects));
        server_reply(
            &mut socket,
            &mut channel,
            next.id,
            ApiResult::Projects {
                projects: Vec::new(),
            },
        )
        .await;
        let _ = socket.next().await;
    });
    let options = ClientOptions {
        request_timeout: Duration::from_millis(200),
        ..ClientOptions::default()
    };
    let client = connect_endpoint(&endpoint, &public, &device, options)
        .await
        .unwrap();
    let result = client
        .handle
        .request(Command::StopSession {
            session_id: "s1".into(),
            run_id: "run1".into(),
            operation_id: "op1".into(),
        })
        .await;
    assert!(matches!(
        result,
        Err(ApiError {
            code: ErrorCode::Unavailable,
            ..
        })
    ));
    allow_reply.send(()).unwrap();
    let refreshed = client.handle.request(Command::ListProjects).await.unwrap();
    assert!(matches!(refreshed, ApiResult::Projects { .. }));
    drop(client);
    timeout(Duration::from_secs(3), server)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn event_overflow_disconnects_instead_of_silently_losing_terminal_order() {
    let (listener, endpoint, host, public, device) = setup().await;
    let (sent, wait_sent) = oneshot::channel();
    let server = tokio::spawn(async move {
        let (mut socket, mut channel) = server_handshake(listener, host).await;
        for n in 0..2 {
            let event = HostMessage::Event {
                event: Event::CatalogChanged {
                    project_id: format!("project-{n}"),
                },
            };
            let frame = channel.seal(&serde_json::to_vec(&event).unwrap()).unwrap();
            server_send(&mut socket, &RelayToClient::FromHost { frame }).await;
        }
        assert!(matches!(
            socket.next().await,
            Some(Ok(Message::Close(_))) | None
        ));
        sent.send(()).unwrap();
    });
    let options = ClientOptions {
        event_capacity: 1,
        ..ClientOptions::default()
    };
    let mut client = connect_endpoint(&endpoint, &public, &device, options)
        .await
        .unwrap();
    timeout(Duration::from_secs(3), wait_sent)
        .await
        .unwrap()
        .unwrap();
    assert!(client.handle.is_closed());
    assert!(client.events.recv().await.is_some());
    assert!(client.events.recv().await.is_none());
    server.await.unwrap();
}

#[tokio::test]
async fn silent_relay_is_treated_as_disconnected() {
    // A network change can leave the socket half-open: the client's pings
    // still go out, but no pong comes back. That silence must end the
    // connection so the caller reconnects (ADR-0230).
    let (listener, endpoint, host, public, device) = setup().await;
    let (done, wait_done) = oneshot::channel::<()>();
    let server = tokio::spawn(async move {
        let (mut socket, _channel) = server_handshake(listener, host).await;
        // Read and drop the pings; never answer.
        while let Some(Ok(message)) = socket.next().await {
            if matches!(message, Message::Close(_)) {
                break;
            }
        }
        let _ = done.send(());
    });
    let options = ClientOptions {
        heartbeat_interval: Duration::from_millis(50),
        liveness_timeout: Duration::from_millis(200),
        ..ClientOptions::default()
    };
    let mut client = connect_endpoint(&endpoint, &public, &device, options)
        .await
        .unwrap();
    // A timeout here means the silent relay kept the connection open.
    let ended = timeout(Duration::from_secs(3), client.events.recv())
        .await
        .unwrap();
    assert!(ended.is_none());
    assert!(client.handle.is_closed());
    timeout(Duration::from_secs(3), wait_done)
        .await
        .unwrap()
        .unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn answered_heartbeats_keep_the_connection_open() {
    let (listener, endpoint, host, public, device) = setup().await;
    let server = tokio::spawn(async move {
        let (mut socket, _channel) = server_handshake(listener, host).await;
        let deadline = tokio::time::Instant::now() + Duration::from_millis(600);
        let mut pongs = 0;
        while let Ok(Some(Ok(message))) = tokio::time::timeout_at(deadline, socket.next()).await {
            if let Message::Text(text) = message
                && serde_json::from_str::<ClientToRelay>(&text).unwrap() == ClientToRelay::Ping
            {
                server_send(&mut socket, &RelayToClient::Pong).await;
                pongs += 1;
            }
        }
        assert!(pongs >= 5, "only {pongs} heartbeats in 600 ms");
        socket
    });
    let options = ClientOptions {
        heartbeat_interval: Duration::from_millis(50),
        liveness_timeout: Duration::from_millis(200),
        ..ClientOptions::default()
    };
    let client = connect_endpoint(&endpoint, &public, &device, options)
        .await
        .unwrap();
    let _socket = timeout(Duration::from_secs(3), server)
        .await
        .unwrap()
        .unwrap();
    assert!(!client.handle.is_closed());
}

fn upload_target() -> crate::upload::UploadTarget {
    crate::upload::UploadTarget {
        session_id: "session-1".into(),
        run_id: "run-1".into(),
        control_generation: 7,
    }
}

/// Acknowledge an upload's chunks like a Host: read every chunk the client
/// sends before it stops to wait for an ack, then answer the oldest. Returns
/// the bytes, the chunk sizes and the most chunks seen in flight.
async fn serve_upload_chunks(
    socket: &mut ServerSocket,
    channel: &mut SecureChannel,
    upload_id: &str,
    size: usize,
) -> (Vec<u8>, Vec<usize>, usize) {
    use muxdock_project_proto::upload::decode_chunk;
    let mut received = Vec::new();
    let mut chunk_sizes = Vec::new();
    let mut waiting = std::collections::VecDeque::new();
    let mut most_in_flight = 0;
    while received.len() < size || !waiting.is_empty() {
        while received.len() < size {
            let request = if waiting.is_empty() {
                server_request(socket, channel).await
            } else {
                match timeout(Duration::from_millis(50), server_request(socket, channel)).await {
                    Ok(request) => request,
                    Err(_) => break,
                }
            };
            let Command::UploadChunk {
                upload_id: id,
                offset,
                data,
            } = request.command
            else {
                unreachable!()
            };
            assert_eq!(id, upload_id);
            assert_eq!(offset, received.len() as u64, "chunks arrive in order");
            let bytes = decode_chunk(&data).unwrap();
            chunk_sizes.push(bytes.len());
            received.extend(bytes);
            waiting.push_back(request.id);
        }
        most_in_flight = most_in_flight.max(waiting.len());
        let id = waiting.pop_front().unwrap();
        server_reply(socket, channel, id, ApiResult::Ok).await;
    }
    (received, chunk_sizes, most_in_flight)
}

#[tokio::test]
async fn upload_streams_ordered_paced_chunks_and_a_checksum() {
    use crate::upload::MIN_CHUNK;
    use muxdock_project_proto::upload::{UPLOAD_CHUNK_MAX_BYTES, UploadDigest};
    let (listener, endpoint, host, public, device) = setup().await;
    let file: Vec<u8> = (0..UPLOAD_CHUNK_MAX_BYTES * 5 + 100)
        .map(|i| u8::try_from(i % 251).unwrap())
        .collect();
    let expected = file.clone();
    let server = tokio::spawn(async move {
        let (mut socket, mut channel) = server_handshake(listener, host).await;
        let begin = server_request(&mut socket, &mut channel).await;
        let Command::UploadBegin {
            upload_id,
            name,
            size,
            control_generation,
            ..
        } = begin.command
        else {
            unreachable!()
        };
        assert_eq!(
            (name.as_str(), size, control_generation),
            ("a.bin", expected.len() as u64, 7)
        );
        server_reply(&mut socket, &mut channel, begin.id, ApiResult::Ok).await;
        let (received, chunk_sizes, most_in_flight) =
            serve_upload_chunks(&mut socket, &mut channel, &upload_id, expected.len()).await;
        assert_eq!(chunk_sizes[0], MIN_CHUNK, "an unmeasured link starts small");
        assert!(
            chunk_sizes.iter().any(|&size| size > MIN_CHUNK),
            "a fast link grows its chunks: {chunk_sizes:?}"
        );
        assert!(
            chunk_sizes
                .iter()
                .all(|&size| size <= UPLOAD_CHUNK_MAX_BYTES)
        );
        assert_eq!(
            most_in_flight, 1,
            "one chunk at a time leaves the link to others"
        );
        assert_eq!(received, expected);
        let finish = server_request(&mut socket, &mut channel).await;
        let Command::UploadFinish { sha256, .. } = finish.command else {
            unreachable!()
        };
        let mut digest = UploadDigest::default();
        digest.update(&expected);
        assert_eq!(sha256, digest.finish());
        server_reply(
            &mut socket,
            &mut channel,
            finish.id,
            ApiResult::Uploaded {
                path: ".muxdock/upload/a.bin".into(),
            },
        )
        .await;
        let _ = socket.next().await;
    });
    let client = connect_endpoint(&endpoint, &public, &device, ClientOptions::default())
        .await
        .unwrap();
    let mut acknowledged = Vec::new();
    let path = crate::upload::send_file(
        &client.handle,
        &upload_target(),
        "a.bin",
        file.len() as u64,
        &mut file.as_slice(),
        &mut |bytes| acknowledged.push(bytes),
    )
    .await
    .unwrap();
    assert_eq!(path, ".muxdock/upload/a.bin");
    assert!(acknowledged.windows(2).all(|pair| pair[0] < pair[1]));
    assert_eq!(*acknowledged.last().unwrap(), file.len() as u64);
    client.handle.close().await;
    timeout(Duration::from_secs(5), server)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn refused_or_short_upload_fails_and_is_aborted_on_the_host() {
    let (listener, endpoint, host, public, device) = setup().await;
    let server = tokio::spawn(async move {
        let (mut socket, mut channel) = server_handshake(listener, host).await;
        // A file that ends before its declared size: Begin, one chunk, abort.
        let begin = server_request(&mut socket, &mut channel).await;
        assert!(matches!(begin.command, Command::UploadBegin { .. }));
        server_reply(&mut socket, &mut channel, begin.id, ApiResult::Ok).await;
        let abort = server_request(&mut socket, &mut channel).await;
        assert!(
            matches!(abort.command, Command::UploadAbort { .. }),
            "no chunk is sent for a short read"
        );
        server_reply(&mut socket, &mut channel, abort.id, ApiResult::Ok).await;
        // A refused begin is reported as the Host's error.
        let begin = server_request(&mut socket, &mut channel).await;
        let payload = HostMessage::Response {
            response: Response {
                id: begin.id,
                result: Err(ApiError {
                    code: ErrorCode::Forbidden,
                    message: "viewing only".into(),
                }),
            },
        };
        let frame = channel
            .seal(&serde_json::to_vec(&payload).unwrap())
            .unwrap();
        server_send(&mut socket, &RelayToClient::FromHost { frame }).await;
        let abort = server_request(&mut socket, &mut channel).await;
        assert!(matches!(abort.command, Command::UploadAbort { .. }));
        server_reply(&mut socket, &mut channel, abort.id, ApiResult::Ok).await;
        let _ = socket.next().await;
    });
    let client = connect_endpoint(&endpoint, &public, &device, ClientOptions::default())
        .await
        .unwrap();
    let short = crate::upload::send_file(
        &client.handle,
        &upload_target(),
        "a.bin",
        10,
        &mut b"abc".as_slice(),
        &mut |_| {},
    )
    .await
    .unwrap_err();
    assert!(short.message.contains("changed"), "{}", short.message);
    // Let the background abort reach the server before the next upload.
    tokio::time::sleep(Duration::from_millis(100)).await;
    let refused = crate::upload::send_file(
        &client.handle,
        &upload_target(),
        "a.bin",
        3,
        &mut b"abc".as_slice(),
        &mut |_| {},
    )
    .await
    .unwrap_err();
    assert_eq!(refused.code, ErrorCode::Forbidden);
    tokio::time::sleep(Duration::from_millis(100)).await;
    client.handle.close().await;
    timeout(Duration::from_secs(5), server)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn hybrid_host_upgrades_the_channel_before_the_first_request() {
    let (listener, endpoint, host, public, device) = setup().await;
    let server = tokio::spawn(async move {
        let (mut socket, mut channel) = server_hybrid_handshake(listener, host).await;
        assert!(channel.is_hybrid());
        let request = server_request(&mut socket, &mut channel).await;
        assert!(matches!(request.command, Command::ListProjects));
        server_reply(
            &mut socket,
            &mut channel,
            request.id,
            ApiResult::Projects {
                projects: Vec::new(),
            },
        )
        .await;
    });
    let client = connect_endpoint(&endpoint, &public, &device, ClientOptions::default())
        .await
        .unwrap();
    assert!(matches!(
        client.handle.request(Command::ListProjects).await.unwrap(),
        ApiResult::Projects { .. }
    ));
    server.await.unwrap();
}
