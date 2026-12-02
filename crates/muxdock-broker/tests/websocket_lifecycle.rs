#![allow(clippy::panic, clippy::too_many_lines, clippy::unwrap_used)]

use std::{io, time::Duration};

use futures_util::{SinkExt, StreamExt};
use muxdock_broker::{config::BrokerConfig, server};
use muxdock_share_proto::{
    SHARE_PROTOCOL_VERSION, SNAPSHOT_FORMAT_VERSION,
    control::{ControlFrameV1, JoinerPhase, decode, encode},
    error::{AttachmentAbortReason, ProtocolErrorCode, RoomCloseReason},
    ids::{ClientId, HostResumeToken, JoinToken, RoomKey, SessionId, SnapshotId, TransferId},
    payload::{
        AttachmentKindV1, AttachmentResultV1, RouteMetadataV1, SealedPayloadV1, SenderId,
        SessionMetadataV1, SessionTargetKindV1, TerminalSeq,
    },
    sealed::{self, Recipient, SealedEnvelopeV1, SequenceTracker},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::oneshot,
    task::JoinHandle,
    time::timeout,
};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream, connect_async,
    tungstenite::{Message, client::IntoClientRequest},
};

const TEST_TIMEOUT: Duration = Duration::from_secs(3);

type TestSocket = WebSocketStream<MaybeTlsStream<TcpStream>>;

struct TestBroker {
    address: std::net::SocketAddr,
    ws_url: String,
    task: JoinHandle<io::Result<()>>,
}

impl TestBroker {
    async fn start() -> Self {
        Self::start_with(|_| {}).await
    }

    async fn start_with(configure: impl FnOnce(&mut BrokerConfig)) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let mut config = BrokerConfig::default();
        config.server.listen = address;
        config.server.public_ws_url = format!("ws://{address}/ws");
        config.limits.unauthenticated_timeout_seconds = 1;
        configure(&mut config);
        let task = tokio::spawn(server::serve(listener, config));
        Self {
            address,
            ws_url: format!("ws://{address}/ws"),
            task,
        }
    }

    async fn start_with_shutdown(
        configure: impl FnOnce(&mut BrokerConfig),
    ) -> (Self, oneshot::Sender<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let mut config = BrokerConfig::default();
        config.server.listen = address;
        config.server.public_ws_url = format!("ws://{address}/ws");
        config.limits.unauthenticated_timeout_seconds = 1;
        configure(&mut config);
        let (shutdown_sender, shutdown_receiver) = oneshot::channel();
        let task = tokio::spawn(server::serve_with_shutdown(listener, config, async move {
            let _received = shutdown_receiver.await;
        }));
        (
            Self {
                address,
                ws_url: format!("ws://{address}/ws"),
                task,
            },
            shutdown_sender,
        )
    }

    async fn connect(&self) -> TestSocket {
        let (socket, response) = connect_async(&self.ws_url).await.unwrap();
        assert_eq!(response.status().as_u16(), 101);
        socket
    }

    /// Connect as if a trusted proxy forwarded the client `source`.
    async fn connect_from(&self, source: &str) -> TestSocket {
        let mut request = self.ws_url.as_str().into_client_request().unwrap();
        request
            .headers_mut()
            .insert("x-forwarded-for", source.parse().unwrap());
        let (socket, response) = connect_async(request).await.unwrap();
        assert_eq!(response.status().as_u16(), 101);
        socket
    }
}

impl Drop for TestBroker {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn send_control(socket: &mut TestSocket, frame: &ControlFrameV1) {
    let encoded = encode(frame).unwrap();
    socket.send(Message::Text(encoded.into())).await.unwrap();
}

async fn recv_control(socket: &mut TestSocket) -> ControlFrameV1 {
    loop {
        let message = timeout(TEST_TIMEOUT, socket.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        match message {
            Message::Text(text) => return decode(text.as_bytes()).unwrap(),
            Message::Ping(payload) => {
                socket.send(Message::Pong(payload)).await.unwrap();
            }
            other => panic!("expected control text frame, got {other:?}"),
        }
    }
}

async fn recv_message(socket: &mut TestSocket) -> Message {
    loop {
        let message = timeout(TEST_TIMEOUT, socket.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        if let Message::Ping(payload) = message {
            socket.send(Message::Pong(payload)).await.unwrap();
            continue;
        }
        return message;
    }
}

async fn http_get(address: std::net::SocketAddr, path: &str) -> String {
    let mut stream = TcpStream::connect(address).await.unwrap();
    stream
        .write_all(
            format!("GET {path} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n")
                .as_bytes(),
        )
        .await
        .unwrap();
    let mut response = Vec::new();
    timeout(TEST_TIMEOUT, stream.read_to_end(&mut response))
        .await
        .unwrap()
        .unwrap();
    String::from_utf8(response).unwrap()
}

async fn recv_binary(socket: &mut TestSocket) -> Vec<u8> {
    match recv_message(socket).await {
        Message::Binary(frame) => frame.to_vec(),
        other => panic!("expected binary frame, got {other:?}"),
    }
}

fn sealed_frame(
    room_key: &RoomKey,
    sid: SessionId,
    sender: SenderId,
    route_seq: u64,
    metadata: RouteMetadataV1,
    payload: &SealedPayloadV1,
) -> (SealedEnvelopeV1, Vec<u8>) {
    let envelope = sealed::seal(room_key, sid, sender, route_seq, metadata, payload).unwrap();
    let frame = sealed::encode(&envelope).unwrap();
    (envelope, frame)
}

async fn send_binary(socket: &mut TestSocket, frame: &[u8]) {
    socket
        .send(Message::Binary(frame.to_vec().into()))
        .await
        .unwrap();
}

fn open_frame(
    room_key: &RoomKey,
    sid: SessionId,
    recipient: Recipient,
    tracker: &mut SequenceTracker,
    frame: &[u8],
) -> SealedPayloadV1 {
    let envelope = sealed::decode(frame).unwrap();
    sealed::open(room_key, sid, recipient, tracker, &envelope).unwrap()
}

async fn expect_close(socket: &mut TestSocket) {
    let message = timeout(TEST_TIMEOUT, socket.next()).await.unwrap();
    match message {
        Some(Ok(Message::Close(_))) | None => {}
        other => panic!("expected websocket close, got {other:?}"),
    }
}

async fn open_host(broker: &TestBroker) -> (TestSocket, SessionId, JoinToken) {
    let (host, sid, token, _resume_token) = open_resumable_host(broker).await;
    (host, sid, token)
}

async fn open_resumable_host(
    broker: &TestBroker,
) -> (TestSocket, SessionId, JoinToken, HostResumeToken) {
    let mut host = broker.connect().await;
    send_control(
        &mut host,
        &ControlFrameV1::HostOpen {
            protocol_version: SHARE_PROTOCOL_VERSION,
            allow_input: true,
        },
    )
    .await;
    let ControlFrameV1::HostOpenOk {
        sid,
        token,
        resume_token,
        attachment_credit_chunks,
    } = recv_control(&mut host).await
    else {
        panic!("expected host_open_ok");
    };
    assert_eq!(attachment_credit_chunks, 8);
    (host, sid, token, resume_token)
}

async fn join_room(
    broker: &TestBroker,
    host: &mut TestSocket,
    sid: SessionId,
    token: &JoinToken,
) -> (TestSocket, ClientId) {
    let mut joiner = broker.connect().await;
    send_control(
        &mut joiner,
        &ControlFrameV1::Join {
            protocol_version: SHARE_PROTOCOL_VERSION,
            sid,
            token: token.clone(),
        },
    )
    .await;

    let ControlFrameV1::JoinOk {
        sid: joined_sid,
        client_id,
        ..
    } = recv_control(&mut joiner).await
    else {
        panic!("expected join_ok");
    };
    assert_eq!(joined_sid, sid);

    let ControlFrameV1::ViewerJoined {
        sid: notified_sid,
        client_id: notified_client,
    } = recv_control(host).await
    else {
        panic!("expected viewer_joined");
    };
    assert_eq!(notified_sid, sid);
    assert_eq!(notified_client, client_id);

    assert_presence(recv_control(host).await, sid, client_id);
    assert_presence(recv_control(&mut joiner).await, sid, client_id);
    (joiner, client_id)
}

fn assert_presence(frame: ControlFrameV1, sid: SessionId, client_id: ClientId) {
    assert_presence_phase(frame, sid, client_id, JoinerPhase::Bootstrapping);
}

fn assert_presence_phase(
    frame: ControlFrameV1,
    sid: SessionId,
    client_id: ClientId,
    phase: JoinerPhase,
) {
    let ControlFrameV1::PresenceChanged {
        sid: presence_sid,
        clients,
    } = frame
    else {
        panic!("expected presence_changed");
    };
    assert_eq!(presence_sid, sid);
    assert_eq!(clients.len(), 1);
    assert_eq!(clients[0].client_id, client_id);
    assert_eq!(clients[0].phase, phase);
}

fn assert_error(frame: &ControlFrameV1, expected: ProtocolErrorCode) {
    let ControlFrameV1::Error { code } = frame else {
        panic!("expected error frame");
    };
    assert_eq!(*code, expected);
}

fn assert_closed(frame: &ControlFrameV1, sid: SessionId, reason: RoomCloseReason) {
    let ControlFrameV1::Closed {
        sid: closed_sid,
        reason: closed_reason,
    } = frame
    else {
        panic!("expected closed frame");
    };
    assert_eq!(*closed_sid, sid);
    assert_eq!(*closed_reason, reason);
}

fn assert_attachment_aborted(
    frame: &ControlFrameV1,
    sid: SessionId,
    client_id: ClientId,
    transfer_id: TransferId,
    reason: AttachmentAbortReason,
) {
    let ControlFrameV1::AttachmentAborted {
        sid: aborted_sid,
        client_id: aborted_client,
        transfer_id: aborted_transfer,
        reason: aborted_reason,
    } = frame
    else {
        panic!("expected attachment_aborted");
    };
    assert_eq!(*aborted_sid, sid);
    assert_eq!(*aborted_client, client_id);
    assert_eq!(*aborted_transfer, transfer_id);
    assert_eq!(*aborted_reason, reason);
}

async fn assert_host_ack_and_active(
    host: &mut TestSocket,
    sid: SessionId,
    client_id: ClientId,
    room_key: &RoomKey,
    expected_ack: &[u8],
) {
    let mut got_ack = false;
    let mut got_active = false;
    let mut tracker = SequenceTracker::default();
    for _ in 0..2 {
        match recv_message(host).await {
            Message::Binary(frame) => {
                assert!(!got_ack);
                assert_eq!(frame.as_ref(), expected_ack);
                assert!(matches!(
                    open_frame(room_key, sid, Recipient::Host, &mut tracker, &frame),
                    SealedPayloadV1::TerminalSnapshotAck { .. }
                ));
                got_ack = true;
            }
            Message::Text(text) => {
                assert!(!got_active);
                assert_presence_phase(
                    decode(text.as_bytes()).unwrap(),
                    sid,
                    client_id,
                    JoinerPhase::Active,
                );
                got_active = true;
            }
            other => panic!("expected snapshot ack or active presence, got {other:?}"),
        }
    }
    assert!(got_ack);
    assert!(got_active);
}

async fn complete_empty_bootstrap(
    host: &mut TestSocket,
    joiner: &mut TestSocket,
    sid: SessionId,
    client_id: ClientId,
    room_key: &RoomKey,
) {
    let snapshot_id = SnapshotId::from_bytes([0xA1; 16]);
    let mut tracker = SequenceTracker::default();
    let snapshot_chunk = vec![0x7F];

    let (_, begin_frame) = sealed_frame(
        room_key,
        sid,
        SenderId::Host,
        1,
        RouteMetadataV1::TerminalSnapshotBegin {
            snapshot_id,
            target_client_id: client_id,
            base_terminal_seq: TerminalSeq::ZERO,
            format_version: SNAPSHOT_FORMAT_VERSION,
            compressed_size: 1,
        },
        &SealedPayloadV1::TerminalSnapshotBegin {
            snapshot_id,
            base_terminal_seq: TerminalSeq::ZERO,
            format_version: SNAPSHOT_FORMAT_VERSION,
            compressed_size: 1,
            decoded_size: 1,
            sha256: [0x11; 32],
        },
    );
    send_binary(host, &begin_frame).await;
    let relayed_begin = recv_binary(joiner).await;
    assert_eq!(relayed_begin, begin_frame);
    assert!(matches!(
        open_frame(
            room_key,
            sid,
            Recipient::Joiner(client_id),
            &mut tracker,
            &relayed_begin,
        ),
        SealedPayloadV1::TerminalSnapshotBegin { .. }
    ));

    let (_, chunk_frame) = sealed_frame(
        room_key,
        sid,
        SenderId::Host,
        1,
        RouteMetadataV1::TerminalSnapshotChunk {
            snapshot_id,
            target_client_id: client_id,
            chunk_index: 0,
            plaintext_len: 1,
        },
        &SealedPayloadV1::TerminalSnapshotChunk {
            snapshot_id,
            chunk_index: 0,
            bytes: snapshot_chunk,
        },
    );
    send_binary(host, &chunk_frame).await;
    let relayed_chunk = recv_binary(joiner).await;
    assert_eq!(relayed_chunk, chunk_frame);
    assert!(matches!(
        open_frame(
            room_key,
            sid,
            Recipient::Joiner(client_id),
            &mut tracker,
            &relayed_chunk,
        ),
        SealedPayloadV1::TerminalSnapshotChunk { .. }
    ));

    let (_, finish_frame) = sealed_frame(
        room_key,
        sid,
        SenderId::Host,
        1,
        RouteMetadataV1::TerminalSnapshotFinish {
            snapshot_id,
            target_client_id: client_id,
            total_chunks: 1,
        },
        &SealedPayloadV1::TerminalSnapshotFinish {
            snapshot_id,
            total_chunks: 1,
        },
    );
    send_binary(host, &finish_frame).await;
    let relayed_finish = recv_binary(joiner).await;
    assert_eq!(relayed_finish, finish_frame);
    assert!(matches!(
        open_frame(
            room_key,
            sid,
            Recipient::Joiner(client_id),
            &mut tracker,
            &relayed_finish,
        ),
        SealedPayloadV1::TerminalSnapshotFinish { .. }
    ));

    let (_, ack_frame) = sealed_frame(
        room_key,
        sid,
        SenderId::Joiner(client_id),
        1,
        RouteMetadataV1::TerminalSnapshotAck {
            snapshot_id,
            base_terminal_seq: TerminalSeq::ZERO,
        },
        &SealedPayloadV1::TerminalSnapshotAck {
            snapshot_id,
            base_terminal_seq: TerminalSeq::ZERO,
        },
    );
    send_binary(joiner, &ack_frame).await;
    assert_host_ack_and_active(host, sid, client_id, room_key, &ack_frame).await;
    assert_presence_phase(
        recv_control(joiner).await,
        sid,
        client_id,
        JoinerPhase::Active,
    );
}

#[tokio::test]
async fn host_open_join_and_presence_round_trip() {
    let broker = TestBroker::start().await;
    let (mut host, sid, token) = open_host(&broker).await;
    let (_joiner, _client_id) = join_room(&broker, &mut host, sid, &token).await;
}

#[tokio::test]
async fn invite_rotation_revokes_old_token_without_dropping_existing_joiner() {
    let broker = TestBroker::start().await;
    let (mut host, sid, old_token) = open_host(&broker).await;
    let (mut existing_joiner, client_id) = join_room(&broker, &mut host, sid, &old_token).await;

    send_control(&mut host, &ControlFrameV1::HostRotateInvite { sid }).await;
    let ControlFrameV1::HostRotateInviteOk {
        sid: rotated_sid,
        token: new_token,
    } = recv_control(&mut host).await
    else {
        panic!("expected host_rotate_invite_ok");
    };
    assert_eq!(rotated_sid, sid);
    assert_ne!(new_token.expose_secret(), old_token.expose_secret());

    let mut revoked = broker.connect().await;
    send_control(
        &mut revoked,
        &ControlFrameV1::Join {
            protocol_version: SHARE_PROTOCOL_VERSION,
            sid,
            token: old_token,
        },
    )
    .await;
    assert_error(
        &recv_control(&mut revoked).await,
        ProtocolErrorCode::TokenRevoked,
    );

    let room_key = RoomKey::from_bytes([0x51; 32]);
    let (_, frame) = sealed_frame(
        &room_key,
        sid,
        SenderId::Host,
        1,
        RouteMetadataV1::SessionInfo,
        &SealedPayloadV1::SessionInfo {
            title: "still shared".to_owned(),
            tool: "ssh".to_owned(),
            metadata: Box::new(muxdock_share_proto::payload::SessionMetadataV1::default()),
        },
    );
    send_binary(&mut host, &frame).await;
    let relayed = recv_binary(&mut existing_joiner).await;
    let mut tracker = SequenceTracker::default();
    assert!(matches!(
        open_frame(
            &room_key,
            sid,
            Recipient::Joiner(client_id),
            &mut tracker,
            &relayed,
        ),
        SealedPayloadV1::SessionInfo { .. }
    ));
}

#[tokio::test]
async fn host_close_notifies_and_disconnects_joiner() {
    let broker = TestBroker::start().await;
    let (mut host, sid, token) = open_host(&broker).await;
    let (mut joiner, _client_id) = join_room(&broker, &mut host, sid, &token).await;

    send_control(&mut host, &ControlFrameV1::HostClose { sid }).await;

    assert_closed(
        &recv_control(&mut host).await,
        sid,
        RoomCloseReason::HostStopped,
    );
    assert_closed(
        &recv_control(&mut joiner).await,
        sid,
        RoomCloseReason::HostStopped,
    );
    expect_close(&mut host).await;
    expect_close(&mut joiner).await;
}

#[tokio::test]
async fn host_disconnect_suspends_room_and_resume_preserves_the_invite() {
    let broker = TestBroker::start().await;
    let (mut host, sid, token, resume_token) = open_resumable_host(&broker).await;
    let (mut joiner, _client_id) = join_room(&broker, &mut host, sid, &token).await;

    host.close(None).await.unwrap();

    assert_closed(
        &recv_control(&mut joiner).await,
        sid,
        RoomCloseReason::HostDisconnected,
    );
    expect_close(&mut joiner).await;

    let mut retry = broker.connect().await;
    send_control(
        &mut retry,
        &ControlFrameV1::Join {
            protocol_version: SHARE_PROTOCOL_VERSION,
            sid,
            token: token.clone(),
        },
    )
    .await;
    assert_error(
        &recv_control(&mut retry).await,
        ProtocolErrorCode::HostUnavailable,
    );
    retry.close(None).await.unwrap();

    let mut resumed_host = broker.connect().await;
    send_control(
        &mut resumed_host,
        &ControlFrameV1::HostResume {
            protocol_version: SHARE_PROTOCOL_VERSION,
            sid,
            resume_token,
            last_terminal_seq: TerminalSeq::ZERO,
        },
    )
    .await;
    assert!(matches!(
        recv_control(&mut resumed_host).await,
        ControlFrameV1::HostResumeOk {
            sid: resumed_sid,
            attachment_credit_chunks: 8,
        } if resumed_sid == sid
    ));

    let (_rejoined, _new_client_id) = join_room(&broker, &mut resumed_host, sid, &token).await;
}

#[tokio::test]
async fn authenticated_resume_replaces_a_half_open_host_and_reboots_viewers() {
    let broker = TestBroker::start().await;
    let (mut stale_host, sid, token, resume_token) = open_resumable_host(&broker).await;
    let (mut stale_joiner, _client_id) = join_room(&broker, &mut stale_host, sid, &token).await;

    let mut resumed_host = broker.connect().await;
    send_control(
        &mut resumed_host,
        &ControlFrameV1::HostResume {
            protocol_version: SHARE_PROTOCOL_VERSION,
            sid,
            resume_token,
            last_terminal_seq: TerminalSeq::ZERO,
        },
    )
    .await;
    assert!(matches!(
        recv_control(&mut resumed_host).await,
        ControlFrameV1::HostResumeOk {
            sid: resumed_sid,
            attachment_credit_chunks: 8,
        } if resumed_sid == sid
    ));

    assert_closed(
        &recv_control(&mut stale_host).await,
        sid,
        RoomCloseReason::HostDisconnected,
    );
    assert_closed(
        &recv_control(&mut stale_joiner).await,
        sid,
        RoomCloseReason::HostDisconnected,
    );
    expect_close(&mut stale_host).await;
    expect_close(&mut stale_joiner).await;

    let (_rejoined, _new_client_id) = join_room(&broker, &mut resumed_host, sid, &token).await;
}

#[tokio::test]
async fn role_violation_returns_typed_error_and_closes() {
    let broker = TestBroker::start().await;
    let (mut host, _sid, _token) = open_host(&broker).await;

    send_control(
        &mut host,
        &ControlFrameV1::HostOpen {
            protocol_version: SHARE_PROTOCOL_VERSION,
            allow_input: true,
        },
    )
    .await;

    assert_error(
        &recv_control(&mut host).await,
        ProtocolErrorCode::InvalidRole,
    );
    expect_close(&mut host).await;
}

#[tokio::test]
async fn sealed_session_info_relays_opaque_and_opens_at_the_joiner() {
    let broker = TestBroker::start().await;
    let (mut host, sid, token) = open_host(&broker).await;
    let (mut joiner, client_id) = join_room(&broker, &mut host, sid, &token).await;
    let room_key = RoomKey::from_bytes([0x41; 32]);
    let expected = SealedPayloadV1::SessionInfo {
        title: "production shell".to_owned(),
        tool: "ssh".to_owned(),
        metadata: Box::new(SessionMetadataV1 {
            project_path: "/srv/muxdock".to_owned(),
            host_label: "developer@prod".to_owned(),
            target_kind: SessionTargetKindV1::Ssh,
            model: Some("claude-opus-4-8".to_owned()),
            ..SessionMetadataV1::default()
        }),
    };
    let (_, frame) = sealed_frame(
        &room_key,
        sid,
        SenderId::Host,
        1,
        RouteMetadataV1::SessionInfo,
        &expected,
    );

    send_binary(&mut host, &frame).await;
    let relayed = recv_binary(&mut joiner).await;
    assert_eq!(relayed, frame);

    let mut tracker = SequenceTracker::default();
    let opened = open_frame(
        &room_key,
        sid,
        Recipient::Joiner(client_id),
        &mut tracker,
        &relayed,
    );
    assert_eq!(opened, expected);
}

#[tokio::test]
async fn snapshot_ack_flushes_catch_up_before_active_presence() {
    let broker = TestBroker::start().await;
    let (mut host, sid, token) = open_host(&broker).await;
    let (mut joiner, client_id) = join_room(&broker, &mut host, sid, &token).await;
    let room_key = RoomKey::from_bytes([0x42; 32]);
    let snapshot_id = SnapshotId::from_bytes([0xB1; 16]);
    let mut joiner_tracker = SequenceTracker::default();

    let (_, begin_frame) = sealed_frame(
        &room_key,
        sid,
        SenderId::Host,
        1,
        RouteMetadataV1::TerminalSnapshotBegin {
            snapshot_id,
            target_client_id: client_id,
            base_terminal_seq: TerminalSeq::ZERO,
            format_version: SNAPSHOT_FORMAT_VERSION,
            compressed_size: 1,
        },
        &SealedPayloadV1::TerminalSnapshotBegin {
            snapshot_id,
            base_terminal_seq: TerminalSeq::ZERO,
            format_version: SNAPSHOT_FORMAT_VERSION,
            compressed_size: 1,
            decoded_size: 1,
            sha256: [0x21; 32],
        },
    );
    send_binary(&mut host, &begin_frame).await;
    let relayed_begin = recv_binary(&mut joiner).await;
    assert_eq!(relayed_begin, begin_frame);
    assert!(matches!(
        open_frame(
            &room_key,
            sid,
            Recipient::Joiner(client_id),
            &mut joiner_tracker,
            &relayed_begin,
        ),
        SealedPayloadV1::TerminalSnapshotBegin { .. }
    ));

    let expected_output = SealedPayloadV1::HostOutput {
        terminal_seq: TerminalSeq::new(1),
        reset: true,
        decoded_len: 14,
        bytes: b"after snapshot".to_vec(),
    };
    let (_, output_frame) = sealed_frame(
        &room_key,
        sid,
        SenderId::Host,
        1,
        RouteMetadataV1::HostOutput {
            terminal_seq: TerminalSeq::new(1),
            plaintext_len: 14,
        },
        &expected_output,
    );
    send_binary(&mut host, &output_frame).await;

    let (_, chunk_frame) = sealed_frame(
        &room_key,
        sid,
        SenderId::Host,
        1,
        RouteMetadataV1::TerminalSnapshotChunk {
            snapshot_id,
            target_client_id: client_id,
            chunk_index: 0,
            plaintext_len: 1,
        },
        &SealedPayloadV1::TerminalSnapshotChunk {
            snapshot_id,
            chunk_index: 0,
            bytes: vec![0x01],
        },
    );
    send_binary(&mut host, &chunk_frame).await;
    let relayed_chunk = recv_binary(&mut joiner).await;
    assert_eq!(relayed_chunk, chunk_frame);
    assert!(matches!(
        open_frame(
            &room_key,
            sid,
            Recipient::Joiner(client_id),
            &mut joiner_tracker,
            &relayed_chunk,
        ),
        SealedPayloadV1::TerminalSnapshotChunk { .. }
    ));

    let (_, finish_frame) = sealed_frame(
        &room_key,
        sid,
        SenderId::Host,
        1,
        RouteMetadataV1::TerminalSnapshotFinish {
            snapshot_id,
            target_client_id: client_id,
            total_chunks: 1,
        },
        &SealedPayloadV1::TerminalSnapshotFinish {
            snapshot_id,
            total_chunks: 1,
        },
    );
    send_binary(&mut host, &finish_frame).await;
    let relayed_finish = recv_binary(&mut joiner).await;
    assert_eq!(relayed_finish, finish_frame);
    assert!(matches!(
        open_frame(
            &room_key,
            sid,
            Recipient::Joiner(client_id),
            &mut joiner_tracker,
            &relayed_finish,
        ),
        SealedPayloadV1::TerminalSnapshotFinish { .. }
    ));

    let (_, ack_frame) = sealed_frame(
        &room_key,
        sid,
        SenderId::Joiner(client_id),
        1,
        RouteMetadataV1::TerminalSnapshotAck {
            snapshot_id,
            base_terminal_seq: TerminalSeq::ZERO,
        },
        &SealedPayloadV1::TerminalSnapshotAck {
            snapshot_id,
            base_terminal_seq: TerminalSeq::ZERO,
        },
    );
    send_binary(&mut joiner, &ack_frame).await;

    let catch_up = recv_binary(&mut joiner).await;
    assert_eq!(catch_up, output_frame);
    assert_eq!(
        open_frame(
            &room_key,
            sid,
            Recipient::Joiner(client_id),
            &mut joiner_tracker,
            &catch_up,
        ),
        expected_output
    );
    assert_presence_phase(
        recv_control(&mut joiner).await,
        sid,
        client_id,
        JoinerPhase::Active,
    );
    assert_host_ack_and_active(&mut host, sid, client_id, &room_key, &ack_frame).await;
}

#[tokio::test]
async fn active_viewer_input_relays_to_host() {
    let broker = TestBroker::start().await;
    let (mut host, sid, token) = open_host(&broker).await;
    let (mut joiner, client_id) = join_room(&broker, &mut host, sid, &token).await;
    let room_key = RoomKey::from_bytes([0x43; 32]);
    complete_empty_bootstrap(&mut host, &mut joiner, sid, client_id, &room_key).await;

    let expected = SealedPayloadV1::ViewerInput {
        bytes: b"ls -la\r".to_vec(),
    };
    let (_, frame) = sealed_frame(
        &room_key,
        sid,
        SenderId::Joiner(client_id),
        1,
        RouteMetadataV1::ViewerInput { plaintext_len: 7 },
        &expected,
    );
    send_binary(&mut joiner, &frame).await;

    let relayed = recv_binary(&mut host).await;
    assert_eq!(relayed, frame);
    let mut tracker = SequenceTracker::default();
    assert_eq!(
        open_frame(&room_key, sid, Recipient::Host, &mut tracker, &relayed,),
        expected
    );
}

#[tokio::test]
async fn duplicate_sealed_route_sequence_returns_error_and_closes_room() {
    let broker = TestBroker::start().await;
    let (mut host, sid, token) = open_host(&broker).await;
    let (mut joiner, _client_id) = join_room(&broker, &mut host, sid, &token).await;
    let room_key = RoomKey::from_bytes([0x44; 32]);
    let (_, frame) = sealed_frame(
        &room_key,
        sid,
        SenderId::Host,
        1,
        RouteMetadataV1::SessionInfo,
        &SealedPayloadV1::SessionInfo {
            title: "replay guard".to_owned(),
            tool: "ssh".to_owned(),
            metadata: Box::new(muxdock_share_proto::payload::SessionMetadataV1::default()),
        },
    );

    send_binary(&mut host, &frame).await;
    assert_eq!(recv_binary(&mut joiner).await, frame);
    send_binary(&mut host, &frame).await;

    assert_error(
        &recv_control(&mut host).await,
        ProtocolErrorCode::InvalidSequence,
    );
    expect_close(&mut host).await;
    assert_closed(
        &recv_control(&mut joiner).await,
        sid,
        RoomCloseReason::HostDisconnected,
    );
    expect_close(&mut joiner).await;
}

#[tokio::test]
async fn malformed_binary_frame_is_rejected() {
    let broker = TestBroker::start().await;
    let mut socket = broker.connect().await;

    socket
        .send(Message::Binary(vec![0x01, 0x02, 0x03].into()))
        .await
        .unwrap();

    assert_error(
        &recv_control(&mut socket).await,
        ProtocolErrorCode::InvalidMessage,
    );
    expect_close(&mut socket).await;
}

#[tokio::test]
async fn websocket_upgrade_respects_full_lifetime_connection_cap() {
    let broker = TestBroker::start_with(|config| {
        config.limits.max_connections = 2;
        config.limits.max_rooms = 1;
        config.limits.max_joiners_per_room = 1;
    })
    .await;
    let _first = broker.connect().await;
    let _second = broker.connect().await;

    let result = connect_async(&broker.ws_url).await;
    match result {
        Err(tokio_tungstenite::tungstenite::Error::Http(response)) => {
            assert_eq!(response.status().as_u16(), 429);
        }
        Ok(_) => panic!("expected the third WebSocket upgrade to be rejected"),
        Err(error) => panic!("expected HTTP 429, got {error}"),
    }
}

#[tokio::test]
async fn unauthenticated_connection_times_out() {
    let broker = TestBroker::start().await;
    let mut socket = broker.connect().await;

    assert_error(
        &recv_control(&mut socket).await,
        ProtocolErrorCode::AuthenticationFailed,
    );
    expect_close(&mut socket).await;
}

#[tokio::test]
async fn bootstrap_timeout_disconnects_only_the_joiner() {
    let broker = TestBroker::start_with(|config| {
        config.limits.bootstrap_timeout_seconds = 1;
        config.limits.room_idle_timeout_seconds = 10;
    })
    .await;
    let (mut host, sid, token) = open_host(&broker).await;
    let (mut joiner, client_id) = join_room(&broker, &mut host, sid, &token).await;

    assert_error(
        &recv_control(&mut joiner).await,
        ProtocolErrorCode::BootstrapTimeout,
    );
    expect_close(&mut joiner).await;

    let ControlFrameV1::ViewerLeft {
        sid: left_sid,
        client_id: left_client,
    } = recv_control(&mut host).await
    else {
        panic!("expected viewer_left");
    };
    assert_eq!(left_sid, sid);
    assert_eq!(left_client, client_id);
    let ControlFrameV1::PresenceChanged {
        sid: presence_sid,
        clients,
    } = recv_control(&mut host).await
    else {
        panic!("expected presence_changed");
    };
    assert_eq!(presence_sid, sid);
    assert!(clients.is_empty());

    send_control(&mut host, &ControlFrameV1::Ping).await;
    assert!(matches!(
        &recv_control(&mut host).await,
        ControlFrameV1::Pong
    ));
}

#[tokio::test]
async fn idle_room_closes_sharing() {
    let broker = TestBroker::start_with(|config| {
        config.limits.bootstrap_timeout_seconds = 1;
        config.limits.room_idle_timeout_seconds = 1;
    })
    .await;
    let (mut host, sid, _token) = open_host(&broker).await;

    assert_closed(
        &recv_control(&mut host).await,
        sid,
        RoomCloseReason::IdleTimeout,
    );
    expect_close(&mut host).await;
}

#[tokio::test]
async fn source_open_rate_limit_is_recoverable() {
    let broker = TestBroker::start_with(|config| {
        config.limits.open_rate_per_minute = 1;
        config.limits.open_rate_burst = 1;
    })
    .await;
    let (_host, _sid, _token) = open_host(&broker).await;
    let mut limited = broker.connect().await;

    send_control(
        &mut limited,
        &ControlFrameV1::HostOpen {
            protocol_version: SHARE_PROTOCOL_VERSION,
            allow_input: true,
        },
    )
    .await;
    assert_error(
        &recv_control(&mut limited).await,
        ProtocolErrorCode::RateLimited,
    );
    send_control(&mut limited, &ControlFrameV1::Ping).await;
    assert!(matches!(
        recv_control(&mut limited).await,
        ControlFrameV1::Pong
    ));
}

#[tokio::test]
async fn one_forwarded_source_cannot_take_every_room_or_connection() {
    let reservation = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let metrics_address = reservation.local_addr().unwrap();
    drop(reservation);
    let broker = TestBroker::start_with(|config| {
        config.server.trust_proxy_headers = true;
        config.server.metrics_listen = Some(metrics_address);
        config.limits.max_connections_per_source = 2;
        config.limits.max_rooms_per_source = 1;
    })
    .await;
    let host_open = ControlFrameV1::HostOpen {
        protocol_version: SHARE_PROTOCOL_VERSION,
        allow_input: true,
    };

    let mut host = broker.connect_from("203.0.113.7").await;
    send_control(&mut host, &host_open).await;
    assert!(matches!(
        recv_control(&mut host).await,
        ControlFrameV1::HostOpenOk { .. }
    ));
    let mut second_room = broker.connect_from("203.0.113.7").await;
    send_control(&mut second_room, &host_open).await;
    assert_error(
        &recv_control(&mut second_room).await,
        ProtocolErrorCode::RateLimited,
    );
    expect_close(&mut second_room).await;

    let _first = broker.connect_from("198.51.100.9").await;
    let _second = broker.connect_from("198.51.100.9").await;
    let mut third = broker.connect_from("198.51.100.9").await;
    assert_error(
        &recv_control(&mut third).await,
        ProtocolErrorCode::RateLimited,
    );
    expect_close(&mut third).await;

    let mut other = broker.connect_from("192.0.2.44").await;
    send_control(&mut other, &host_open).await;
    assert!(matches!(
        recv_control(&mut other).await,
        ControlFrameV1::HostOpenOk { .. }
    ));

    let response = http_get(metrics_address, "/metrics").await;
    assert!(response.contains("broker_rate_limit_hit_total{scope=\"source_rooms\"} 1\n"));
    assert!(response.contains("broker_rate_limit_hit_total{scope=\"source_connections\"} 1\n"));
}

#[tokio::test]
async fn failed_join_budget_blocks_repeated_bad_tokens() {
    let broker = TestBroker::start_with(|config| {
        config.limits.join_rate_per_minute = 10;
        config.limits.join_rate_burst = 10;
        config.limits.failed_join_rate_per_minute = 1;
        config.limits.failed_join_rate_burst = 1;
    })
    .await;
    let (_host, sid, _token) = open_host(&broker).await;

    let mut first = broker.connect().await;
    send_control(
        &mut first,
        &ControlFrameV1::Join {
            protocol_version: SHARE_PROTOCOL_VERSION,
            sid,
            token: JoinToken::from_bytes([0xEE; 32]),
        },
    )
    .await;
    assert_error(
        &recv_control(&mut first).await,
        ProtocolErrorCode::InviteInvalid,
    );

    let mut second = broker.connect().await;
    send_control(
        &mut second,
        &ControlFrameV1::Join {
            protocol_version: SHARE_PROTOCOL_VERSION,
            sid,
            token: JoinToken::from_bytes([0xEF; 32]),
        },
    )
    .await;
    assert_error(
        &recv_control(&mut second).await,
        ProtocolErrorCode::RateLimited,
    );
}

#[tokio::test]
async fn private_observability_exposes_fixed_metrics_and_bounded_session_traffic() {
    let reservation = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let metrics_address = reservation.local_addr().unwrap();
    drop(reservation);
    let broker = TestBroker::start_with(|config| {
        config.server.metrics_listen = Some(metrics_address);
    })
    .await;
    let (mut host, sid, token) = open_host(&broker).await;

    let response = http_get(metrics_address, "/metrics").await;
    assert!(response.starts_with("HTTP/1.1 200 OK\r\n"));
    assert!(response.contains("content-type: text/plain; version=0.0.4; charset=utf-8"));
    assert!(response.contains("broker_ws_connections_open 1\n"));
    assert!(response.contains("broker_rooms_open 1\n"));
    assert!(response.contains("broker_host_open_total 1\n"));
    assert!(response.contains("broker_join_reject_total{code=\"invite_invalid\"} 0\n"));
    assert!(!response.contains(&sid.to_string()));
    assert!(!response.contains(token.to_base64url().as_str()));

    let public_response = http_get(broker.address, "/metrics").await;
    assert!(public_response.starts_with("HTTP/1.1 404 Not Found\r\n"));

    let (mut joiner, _client_id) = join_room(&broker, &mut host, sid, &token).await;
    let room_key = RoomKey::from_bytes([0x91; 32]);
    let (_, frame) = sealed_frame(
        &room_key,
        sid,
        SenderId::Host,
        1,
        RouteMetadataV1::SessionInfo,
        &SealedPayloadV1::SessionInfo {
            title: "private traffic probe".to_owned(),
            tool: "shell".to_owned(),
            metadata: Box::new(SessionMetadataV1::default()),
        },
    );
    send_binary(&mut host, &frame).await;
    assert_eq!(recv_binary(&mut joiner).await, frame);

    let response = http_get(metrics_address, "/traffic").await;
    assert!(response.starts_with("HTTP/1.1 200 OK\r\n"));
    assert!(response.contains("content-type: application/json; charset=utf-8"));
    assert!(response.contains("cache-control: no-store"));
    let (_, body) = response.split_once("\r\n\r\n").unwrap();
    let report: serde_json::Value = serde_json::from_str(body).unwrap();
    assert_eq!(report["schema_version"], 1);
    assert_eq!(
        report["accounting"],
        "successfully_queued_sealed_websocket_binary_payload_bytes"
    );
    assert_eq!(report["totals"]["host_to_joiner"]["frames"], 1);
    assert_eq!(
        report["totals"]["host_to_joiner"]["bytes"],
        u64::try_from(frame.len()).unwrap()
    );
    assert_eq!(report["totals"]["joiner_to_host"]["frames"], 0);
    assert_eq!(report["active_sessions"].as_array().unwrap().len(), 1);
    let session = &report["active_sessions"][0];
    assert_eq!(session["sid"], sid.to_string());
    assert_eq!(session["host_suspended"], false);
    assert_eq!(session["joiners_connected"], 1);
    assert_eq!(session["traffic"], report["totals"]);
    assert!(!body.contains(token.to_base64url().as_str()));
    assert!(!body.contains("client_id"));
    assert!(!body.contains("connection_id"));
    assert!(!body.contains("private traffic probe"));

    let public_response = http_get(broker.address, "/traffic").await;
    assert!(public_response.starts_with("HTTP/1.1 404 Not Found\r\n"));
}

#[tokio::test]
async fn graceful_shutdown_closes_rooms_and_both_listeners() {
    let reservation = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let metrics_address = reservation.local_addr().unwrap();
    drop(reservation);
    let (mut broker, shutdown) = TestBroker::start_with_shutdown(|config| {
        config.server.metrics_listen = Some(metrics_address);
    })
    .await;
    let (mut host, sid, token) = open_host(&broker).await;
    let (mut joiner, _client_id) = join_room(&broker, &mut host, sid, &token).await;

    shutdown.send(()).unwrap();
    assert_closed(
        &recv_control(&mut host).await,
        sid,
        RoomCloseReason::BrokerShutdown,
    );
    assert_closed(
        &recv_control(&mut joiner).await,
        sid,
        RoomCloseReason::BrokerShutdown,
    );
    expect_close(&mut host).await;
    expect_close(&mut joiner).await;

    timeout(TEST_TIMEOUT, &mut broker.task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(TcpStream::connect(broker.address).await.is_err());
    assert!(TcpStream::connect(metrics_address).await.is_err());
}

#[tokio::test]
async fn saved_rooms_survive_a_broker_restart() {
    let directory =
        std::env::temp_dir().join(format!("muxdock-broker-restart-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let state_path = directory.join("rooms.json");
    let _ = std::fs::remove_file(&state_path);

    let first_state = state_path.clone();
    let (mut first, shutdown) = TestBroker::start_with_shutdown(move |config| {
        config.server.state_path = Some(first_state);
    })
    .await;
    let (mut host, sid, token, resume_token) = open_resumable_host(&first).await;
    let (mut viewer, _client_id) = join_room(&first, &mut host, sid, &token).await;

    shutdown.send(()).unwrap();
    // No `closed` frame: both sockets just end, as on a network drop, so the
    // clients reconnect instead of ending the share.
    expect_close(&mut host).await;
    expect_close(&mut viewer).await;
    timeout(TEST_TIMEOUT, &mut first.task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(state_path.exists());

    let second_state = state_path.clone();
    let second = TestBroker::start_with(move |config| {
        config.server.state_path = Some(second_state);
    })
    .await;
    let mut early_viewer = second.connect().await;
    send_control(
        &mut early_viewer,
        &ControlFrameV1::Join {
            protocol_version: SHARE_PROTOCOL_VERSION,
            sid,
            token: token.clone(),
        },
    )
    .await;
    assert_error(
        &recv_control(&mut early_viewer).await,
        ProtocolErrorCode::HostUnavailable,
    );
    assert!(!state_path.exists(), "the new process takes the file");

    let mut resumed_host = second.connect().await;
    send_control(
        &mut resumed_host,
        &ControlFrameV1::HostResume {
            protocol_version: SHARE_PROTOCOL_VERSION,
            sid,
            resume_token,
            last_terminal_seq: TerminalSeq::ZERO,
        },
    )
    .await;
    assert!(matches!(
        recv_control(&mut resumed_host).await,
        ControlFrameV1::HostResumeOk {
            sid: resumed_sid,
            attachment_credit_chunks: 8,
        } if resumed_sid == sid
    ));
    let (_rejoined, _new_client_id) = join_room(&second, &mut resumed_host, sid, &token).await;
}

#[tokio::test]
async fn encrypted_attachment_credit_lifecycle_relays_end_to_end() {
    let broker = TestBroker::start().await;
    let (mut host, sid, token) = open_host(&broker).await;
    let (mut joiner, client_id) = join_room(&broker, &mut host, sid, &token).await;
    let room_key = RoomKey::from_bytes([0xC1; 32]);
    let transfer_id = TransferId::from_bytes([0xC2; 16]);
    complete_empty_bootstrap(&mut host, &mut joiner, sid, client_id, &room_key).await;
    let mut host_tracker = SequenceTracker::default();
    let mut joiner_tracker = SequenceTracker::default();

    let (_, offer) = sealed_frame(
        &room_key,
        sid,
        SenderId::Joiner(client_id),
        1,
        RouteMetadataV1::AttachmentOffer {
            transfer_id,
            declared_size: 1,
        },
        &SealedPayloadV1::AttachmentOffer {
            transfer_id,
            kind: AttachmentKindV1::Image,
            declared_size: 1,
            display_name: "secret-shot.png".into(),
            mime: Some("image/png".into()),
        },
    );
    send_binary(&mut joiner, &offer).await;
    let relayed_offer = recv_binary(&mut host).await;
    assert_eq!(relayed_offer, offer);
    assert!(matches!(
        open_frame(
            &room_key,
            sid,
            Recipient::Host,
            &mut host_tracker,
            &relayed_offer,
        ),
        SealedPayloadV1::AttachmentOffer { .. }
    ));

    let (_, initial_ack) = sealed_frame(
        &room_key,
        sid,
        SenderId::Host,
        1,
        RouteMetadataV1::AttachmentAck {
            transfer_id,
            client_id,
            next_chunk_index: 0,
            credit_chunks: 1,
        },
        &SealedPayloadV1::AttachmentAck {
            transfer_id,
            next_chunk_index: 0,
            credit_chunks: 1,
        },
    );
    send_binary(&mut host, &initial_ack).await;
    let relayed_ack = recv_binary(&mut joiner).await;
    assert_eq!(relayed_ack, initial_ack);
    assert!(matches!(
        open_frame(
            &room_key,
            sid,
            Recipient::Joiner(client_id),
            &mut joiner_tracker,
            &relayed_ack,
        ),
        SealedPayloadV1::AttachmentAck { .. }
    ));

    let (_, chunk) = sealed_frame(
        &room_key,
        sid,
        SenderId::Joiner(client_id),
        1,
        RouteMetadataV1::AttachmentChunk {
            transfer_id,
            client_id,
            chunk_index: 0,
            plaintext_len: 1,
        },
        &SealedPayloadV1::AttachmentChunk {
            transfer_id,
            chunk_index: 0,
            bytes: vec![0xC3],
        },
    );
    send_binary(&mut joiner, &chunk).await;
    let relayed_chunk = recv_binary(&mut host).await;
    assert_eq!(relayed_chunk, chunk);
    assert!(matches!(
        open_frame(
            &room_key,
            sid,
            Recipient::Host,
            &mut host_tracker,
            &relayed_chunk,
        ),
        SealedPayloadV1::AttachmentChunk { .. }
    ));

    let (_, final_ack) = sealed_frame(
        &room_key,
        sid,
        SenderId::Host,
        2,
        RouteMetadataV1::AttachmentAck {
            transfer_id,
            client_id,
            next_chunk_index: 1,
            credit_chunks: 0,
        },
        &SealedPayloadV1::AttachmentAck {
            transfer_id,
            next_chunk_index: 1,
            credit_chunks: 0,
        },
    );
    send_binary(&mut host, &final_ack).await;
    let relayed_final_ack = recv_binary(&mut joiner).await;
    assert_eq!(relayed_final_ack, final_ack);
    assert!(matches!(
        open_frame(
            &room_key,
            sid,
            Recipient::Joiner(client_id),
            &mut joiner_tracker,
            &relayed_final_ack,
        ),
        SealedPayloadV1::AttachmentAck { .. }
    ));

    let (_, finish) = sealed_frame(
        &room_key,
        sid,
        SenderId::Joiner(client_id),
        1,
        RouteMetadataV1::AttachmentFinish {
            transfer_id,
            client_id,
        },
        &SealedPayloadV1::AttachmentFinish {
            transfer_id,
            total_size: 1,
            total_chunks: 1,
            sha256: [0xC4; 32],
        },
    );
    send_binary(&mut joiner, &finish).await;
    let relayed_finish = recv_binary(&mut host).await;
    assert_eq!(relayed_finish, finish);
    assert!(matches!(
        open_frame(
            &room_key,
            sid,
            Recipient::Host,
            &mut host_tracker,
            &relayed_finish,
        ),
        SealedPayloadV1::AttachmentFinish { .. }
    ));

    let (_, result) = sealed_frame(
        &room_key,
        sid,
        SenderId::Host,
        1,
        RouteMetadataV1::AttachmentResult {
            transfer_id,
            client_id,
        },
        &SealedPayloadV1::AttachmentResult {
            transfer_id,
            result: AttachmentResultV1::Accepted {
                reference: "@.muxdock/upload/secret-shot.png".into(),
            },
        },
    );
    send_binary(&mut host, &result).await;
    let relayed_result = recv_binary(&mut joiner).await;
    assert_eq!(relayed_result, result);
    assert!(matches!(
        open_frame(
            &room_key,
            sid,
            Recipient::Joiner(client_id),
            &mut joiner_tracker,
            &relayed_result,
        ),
        SealedPayloadV1::AttachmentResult { .. }
    ));
}

#[tokio::test]
async fn attachment_chunk_before_credit_aborts_transfer_without_closing_room() {
    let broker = TestBroker::start().await;
    let (mut host, sid, token) = open_host(&broker).await;
    let (mut joiner, client_id) = join_room(&broker, &mut host, sid, &token).await;
    let room_key = RoomKey::from_bytes([0xD1; 32]);
    let transfer_id = TransferId::from_bytes([0xD2; 16]);
    complete_empty_bootstrap(&mut host, &mut joiner, sid, client_id, &room_key).await;

    let (_, offer) = sealed_frame(
        &room_key,
        sid,
        SenderId::Joiner(client_id),
        1,
        RouteMetadataV1::AttachmentOffer {
            transfer_id,
            declared_size: 1,
        },
        &SealedPayloadV1::AttachmentOffer {
            transfer_id,
            kind: AttachmentKindV1::File,
            declared_size: 1,
            display_name: "secret.bin".into(),
            mime: None,
        },
    );
    send_binary(&mut joiner, &offer).await;
    assert_eq!(recv_binary(&mut host).await, offer);

    let (_, chunk) = sealed_frame(
        &room_key,
        sid,
        SenderId::Joiner(client_id),
        1,
        RouteMetadataV1::AttachmentChunk {
            transfer_id,
            client_id,
            chunk_index: 0,
            plaintext_len: 1,
        },
        &SealedPayloadV1::AttachmentChunk {
            transfer_id,
            chunk_index: 0,
            bytes: vec![1],
        },
    );
    send_binary(&mut joiner, &chunk).await;
    assert_error(
        &recv_control(&mut joiner).await,
        ProtocolErrorCode::AttachmentProtocolError,
    );
    assert_attachment_aborted(
        &recv_control(&mut joiner).await,
        sid,
        client_id,
        transfer_id,
        AttachmentAbortReason::InvalidChunk,
    );
    assert_attachment_aborted(
        &recv_control(&mut host).await,
        sid,
        client_id,
        transfer_id,
        AttachmentAbortReason::InvalidChunk,
    );

    send_control(&mut host, &ControlFrameV1::Ping).await;
    assert!(matches!(
        &recv_control(&mut host).await,
        ControlFrameV1::Pong
    ));
}

#[tokio::test]
async fn stalled_attachment_times_out_without_disconnecting_members() {
    let broker = TestBroker::start_with(|config| {
        config.limits.bootstrap_timeout_seconds = 1;
        config.limits.attachment_idle_timeout_seconds = 1;
        config.limits.room_idle_timeout_seconds = 10;
    })
    .await;
    let (mut host, sid, token) = open_host(&broker).await;
    let (mut joiner, client_id) = join_room(&broker, &mut host, sid, &token).await;
    let room_key = RoomKey::from_bytes([0xE1; 32]);
    let transfer_id = TransferId::from_bytes([0xE2; 16]);
    complete_empty_bootstrap(&mut host, &mut joiner, sid, client_id, &room_key).await;

    let (_, offer) = sealed_frame(
        &room_key,
        sid,
        SenderId::Joiner(client_id),
        1,
        RouteMetadataV1::AttachmentOffer {
            transfer_id,
            declared_size: 1,
        },
        &SealedPayloadV1::AttachmentOffer {
            transfer_id,
            kind: AttachmentKindV1::File,
            declared_size: 1,
            display_name: "timeout.bin".into(),
            mime: None,
        },
    );
    send_binary(&mut joiner, &offer).await;
    assert_eq!(recv_binary(&mut host).await, offer);

    assert_attachment_aborted(
        &recv_control(&mut host).await,
        sid,
        client_id,
        transfer_id,
        AttachmentAbortReason::Timeout,
    );
    assert_attachment_aborted(
        &recv_control(&mut joiner).await,
        sid,
        client_id,
        transfer_id,
        AttachmentAbortReason::Timeout,
    );

    send_control(&mut joiner, &ControlFrameV1::Ping).await;
    assert!(matches!(
        recv_control(&mut joiner).await,
        ControlFrameV1::Pong
    ));
}
