#![allow(clippy::panic, clippy::too_many_lines, clippy::unwrap_used)]

//! End-to-end Agent Bridge relay checks.  The executor in these tests is an
//! in-memory peer: no shell or SSH process is started.  The important property
//! here is that the broker sees only an encrypted frame and routes it according
//! to the bridge room roles.

use std::{io, time::Duration};

use futures_util::{SinkExt, StreamExt};
use muxdock_broker::{config::BrokerConfig, server};
use muxdock_share_proto::{
    SHARE_PROTOCOL_VERSION,
    control::{ControlFrameV1, JoinerPhase, decode, encode},
    error::ProtocolErrorCode,
    execution::{
        AGENT_BRIDGE_PROTOCOL_VERSION, CapabilityAdvertisementV1, ExecuteRequestV1,
        ExecutionCapabilityKindV1, ExecutionCapabilityV1, ExecutionEventV1, ExecutionOperationV1,
        ExecutionOutputStreamV1, ExecutionResultV1, ExecutionTerminationV1,
    },
    execution_state::{Admission, ExecutorGate, HostSession, ToolOutcome},
    ids::{ClientId, HostResumeToken, JoinToken, RoomKey, SessionId},
    payload::{RouteMetadataV1, SealedPayloadV1, SenderId, TerminalSeq},
    sealed::{self, Recipient, SequenceTracker},
};
use tokio::{net::TcpListener, task::JoinHandle, time::timeout};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async, tungstenite::Message};

const TIMEOUT: Duration = Duration::from_secs(3);
type Socket = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

struct Broker {
    url: String,
    task: JoinHandle<io::Result<()>>,
}

impl Broker {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let mut config = BrokerConfig::default();
        config.server.listen = address;
        config.server.public_ws_url = format!("ws://{address}/ws");
        config.limits.unauthenticated_timeout_seconds = 1;
        let task = tokio::spawn(server::serve(listener, config));
        Self {
            url: format!("ws://{address}/ws"),
            task,
        }
    }

    async fn connect(&self) -> Socket {
        connect_async(&self.url).await.unwrap().0
    }
}

impl Drop for Broker {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn send_control(socket: &mut Socket, frame: &ControlFrameV1) {
    socket
        .send(Message::Text(encode(frame).unwrap().into()))
        .await
        .unwrap();
}

async fn recv(socket: &mut Socket) -> Message {
    loop {
        let message = timeout(TIMEOUT, socket.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        if let Message::Ping(payload) = message {
            socket.send(Message::Pong(payload)).await.unwrap();
        } else {
            return message;
        }
    }
}

async fn assert_error(socket: &mut Socket, expected: ProtocolErrorCode) {
    let ControlFrameV1::Error { code } = recv_control(socket).await else {
        panic!("expected error frame")
    };
    assert_eq!(code, expected);
}

async fn assert_error_then_close(socket: &mut Socket, expected: ProtocolErrorCode) {
    assert_error(socket, expected).await;
    let result = timeout(TIMEOUT, socket.next()).await.unwrap();
    assert!(matches!(
        result,
        None | Some(Err(_) | Ok(Message::Close(_)))
    ));
}

async fn recv_envelope(socket: &mut Socket) -> sealed::SealedEnvelopeV1 {
    match recv(socket).await {
        Message::Binary(frame) => sealed::decode(&frame).unwrap(),
        other => panic!("expected encrypted binary frame, got {other:?}"),
    }
}

async fn recv_control(socket: &mut Socket) -> ControlFrameV1 {
    match recv(socket).await {
        Message::Text(text) => decode(text.as_bytes()).unwrap(),
        other => panic!("expected control frame, got {other:?}"),
    }
}

fn assert_presence(frame: ControlFrameV1, sid: SessionId, client_id: ClientId) {
    let ControlFrameV1::PresenceChanged {
        sid: got_sid,
        clients,
    } = frame
    else {
        panic!("expected presence_changed")
    };
    assert_eq!(got_sid, sid);
    assert_eq!(
        clients,
        vec![muxdock_share_proto::control::ClientPresence {
            client_id,
            phase: JoinerPhase::Active
        }]
    );
}

async fn open_bridge(broker: &Broker) -> (Socket, SessionId, muxdock_share_proto::ids::JoinToken) {
    let (host, sid, token, _) = open_bridge_with_resume_token(broker).await;
    (host, sid, token)
}

async fn open_bridge_with_resume_token(
    broker: &Broker,
) -> (Socket, SessionId, JoinToken, HostResumeToken) {
    let mut host = broker.connect().await;
    send_control(
        &mut host,
        &ControlFrameV1::BridgeOpen {
            protocol_version: SHARE_PROTOCOL_VERSION,
        },
    )
    .await;
    let ControlFrameV1::HostOpenOk {
        sid,
        token,
        resume_token,
        ..
    } = recv_control(&mut host).await
    else {
        panic!("expected host_open_ok")
    };
    (host, sid, token, resume_token)
}

async fn open_terminal_room(
    broker: &Broker,
) -> (Socket, SessionId, muxdock_share_proto::ids::JoinToken) {
    let mut host = broker.connect().await;
    send_control(
        &mut host,
        &ControlFrameV1::HostOpen {
            protocol_version: SHARE_PROTOCOL_VERSION,
            allow_input: true,
        },
    )
    .await;
    let ControlFrameV1::HostOpenOk { sid, token, .. } = recv_control(&mut host).await else {
        panic!("expected host_open_ok")
    };
    (host, sid, token)
}

async fn join_bridge(
    broker: &Broker,
    host: &mut Socket,
    sid: SessionId,
    token: &muxdock_share_proto::ids::JoinToken,
) -> (Socket, ClientId) {
    let mut executor = broker.connect().await;
    send_control(
        &mut executor,
        &ControlFrameV1::BridgeJoin {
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
    } = recv_control(&mut executor).await
    else {
        panic!("expected join_ok")
    };
    assert_eq!(joined_sid, sid);
    assert!(
        matches!(recv_control(host).await, ControlFrameV1::ViewerJoined { sid: got, client_id: got_client } if got == sid && got_client == client_id)
    );
    assert_presence(recv_control(host).await, sid, client_id);
    assert_presence(recv_control(&mut executor).await, sid, client_id);
    (executor, client_id)
}

fn encrypted_request(
    key: &RoomKey,
    sid: SessionId,
    client_id: ClientId,
    route_seq: u64,
    request_id: &str,
    argument: &str,
) -> Vec<u8> {
    let payload = SealedPayloadV1::ExecutionRequest {
        request: Box::new(request(request_id, argument)),
    };
    seal_request(key, sid, client_id, route_seq, &payload)
}

fn request(request_id: &str, argument: &str) -> ExecuteRequestV1 {
    ExecuteRequestV1 {
        protocol_version: AGENT_BRIDGE_PROTOCOL_VERSION,
        request_id: request_id.into(),
        run_id: "run-1".into(),
        capability_id: "ssh-1".into(),
        cwd_relative: String::new(),
        argv: vec!["mock-echo".into(), argument.into()],
        timeout_ms: 5_000,
    }
}

fn capabilities() -> CapabilityAdvertisementV1 {
    CapabilityAdvertisementV1 {
        protocol_version: AGENT_BRIDGE_PROTOCOL_VERSION,
        generation: 1,
        capabilities: vec![ExecutionCapabilityV1 {
            capability_id: "ssh-1".into(),
            kind: ExecutionCapabilityKindV1::SshTarget,
            label: "Client-selected test target".into(),
            operations: vec![ExecutionOperationV1::Execute],
            max_timeout_ms: 5_000,
        }],
    }
}

fn seal_request(
    key: &RoomKey,
    sid: SessionId,
    client_id: ClientId,
    route_seq: u64,
    payload: &SealedPayloadV1,
) -> Vec<u8> {
    sealed::encode(
        &sealed::seal(
            key,
            sid,
            SenderId::Host,
            route_seq,
            RouteMetadataV1::ExecutionRequest {
                target_client_id: client_id,
            },
            payload,
        )
        .unwrap(),
    )
    .unwrap()
}

fn encrypted_event(
    key: &RoomKey,
    sid: SessionId,
    client_id: ClientId,
    route_seq: u64,
    event: ExecutionEventV1,
) -> Vec<u8> {
    let payload = SealedPayloadV1::ExecutionEvent {
        event: Box::new(event),
    };
    sealed::encode(
        &sealed::seal(
            key,
            sid,
            SenderId::Joiner(client_id),
            route_seq,
            RouteMetadataV1::ExecutionEvent,
            &payload,
        )
        .unwrap(),
    )
    .unwrap()
}

#[tokio::test]
async fn bridge_agent_consumes_two_results_with_a_dependent_second_request() {
    let broker = Broker::start().await;
    let (mut host, sid, token) = open_bridge(&broker).await;
    let (mut executor, client_id) = join_bridge(&broker, &mut host, sid, &token).await;
    let key = RoomKey::from_bytes([0x44; 32]);
    let local_capabilities = capabilities();
    let mut gate = ExecutorGate::new(local_capabilities.clone()).unwrap();
    let advertisement = SealedPayloadV1::ExecutionCapabilities {
        advertisement: Box::new(local_capabilities),
    };
    let advertisement_frame = sealed::encode(
        &sealed::seal(
            &key,
            sid,
            SenderId::Joiner(client_id),
            1,
            RouteMetadataV1::ExecutionCapabilities,
            &advertisement,
        )
        .unwrap(),
    )
    .unwrap();
    executor
        .send(Message::Binary(advertisement_frame.into()))
        .await
        .unwrap();

    // Identity comes from the authenticated envelope, capabilities from its
    // decrypted payload; neither is substituted with a Host-side fixture.
    let envelope = recv_envelope(&mut host).await;
    let mut host_tracker = SequenceTracker::default();
    let mut executor_tracker = SequenceTracker::default();
    let SealedPayloadV1::ExecutionCapabilities { advertisement } =
        sealed::open(&key, sid, Recipient::Host, &mut host_tracker, &envelope).unwrap()
    else {
        panic!("expected capability advertisement")
    };
    let SenderId::Joiner(bound_executor) = envelope.sender else {
        panic!("capabilities must originate from the executor")
    };
    assert_eq!(bound_executor, client_id);
    let mut agent = HostSession::new(bound_executor, *advertisement).unwrap();
    let mut argument = String::from("hello");
    let mut completed_requests = Vec::new();
    let mut execution_count = 0;
    let mut event_route_sequence = 0;

    for request_sequence in 1..=2 {
        let request_id = format!("req-{request_sequence}");
        let pending = request(&request_id, &argument);
        agent.begin(&pending).unwrap();
        let payload = SealedPayloadV1::ExecutionRequest {
            request: Box::new(pending),
        };
        let frame = seal_request(&key, sid, client_id, request_sequence, &payload);
        host.send(Message::Binary(frame.into())).await.unwrap();

        let envelope = recv_envelope(&mut executor).await;
        let SealedPayloadV1::ExecutionRequest { request } = sealed::open(
            &key,
            sid,
            Recipient::Joiner(client_id),
            &mut executor_tracker,
            &envelope,
        )
        .unwrap() else {
            panic!("expected tool request")
        };
        assert_eq!(gate.admit(&request).unwrap(), Admission::Execute);
        assert_eq!(gate.admit(&request).unwrap(), Admission::AlreadyAccepted);

        // This finite in-memory tool is the only mock. Its stdout is derived
        // from the received argv, and protocol deduplication precedes execution.
        assert_eq!(request.argv.len(), 2);
        assert_eq!(request.argv[0], "mock-echo");
        let stdout = request.argv[1].as_bytes().to_vec();
        execution_count += 1;
        let completion = ExecutionEventV1::Finished {
            request_id: request.request_id.clone(),
            run_id: request.run_id.clone(),
            result: Box::new(ExecutionResultV1 {
                termination: ExecutionTerminationV1 {
                    exit_code: Some(0),
                    signal: None,
                },
                stdout: stdout.clone(),
                stderr: Vec::new(),
                output_truncated: false,
                duration_ms: 2,
            }),
        };
        let events = [
            ExecutionEventV1::Started {
                request_id: request.request_id.clone(),
                run_id: request.run_id.clone(),
            },
            ExecutionEventV1::Output {
                request_id: request.request_id.clone(),
                run_id: request.run_id.clone(),
                sequence: 1,
                stream: ExecutionOutputStreamV1::Stdout,
                bytes: stdout,
            },
            completion.clone(),
        ];
        for event in events {
            if matches!(event, ExecutionEventV1::Finished { .. }) {
                gate.complete(event.clone()).unwrap();
            }
            event_route_sequence += 1;
            let frame = encrypted_event(&key, sid, client_id, event_route_sequence, event);
            executor.send(Message::Binary(frame.into())).await.unwrap();
        }
        assert_eq!(
            gate.admit(&request).unwrap(),
            Admission::Replay(Box::new(completion))
        );

        // Each authenticated event feeds the same pending HostSession and
        // replay tracker. A new tool request is created only after ToolReply.
        let mut tool_reply = None;
        for event_index in 0..3 {
            let envelope = recv_envelope(&mut host).await;
            let SealedPayloadV1::ExecutionEvent { event } =
                sealed::open(&key, sid, Recipient::Host, &mut host_tracker, &envelope).unwrap()
            else {
                panic!("expected tool event")
            };
            let SenderId::Joiner(sender) = envelope.sender else {
                panic!("tool result must originate from the executor")
            };
            let reply = agent.receive(sender, &event).unwrap();
            if event_index < 2 {
                assert!(reply.is_none());
            } else {
                tool_reply = Some(reply.unwrap());
            }
        }
        let reply = tool_reply.unwrap();
        assert_eq!(reply.request_id, request_id);
        assert_eq!(reply.run_id, "run-1");
        completed_requests.push(reply.request_id);
        let ToolOutcome::Finished(result) = reply.outcome else {
            panic!("expected completed tool reply")
        };
        assert_eq!(result.termination.exit_code, Some(0));
        assert_eq!(result.stdout, argument.as_bytes());
        if request_sequence == 1 {
            argument = String::from_utf8(result.stdout).unwrap() + "-next";
        } else {
            assert_eq!(result.stdout, b"hello-next");
        }
    }
    assert_eq!(completed_requests, ["req-1", "req-2"]);
    assert_eq!(execution_count, 2);
    assert!(agent.disconnect().is_none());
}
#[tokio::test]
async fn bridge_rejects_bad_token_second_executor_and_cross_room_route() {
    let broker = Broker::start().await;
    let (mut host, sid, token) = open_bridge(&broker).await;
    let mut bad = broker.connect().await;
    send_control(
        &mut bad,
        &ControlFrameV1::BridgeJoin {
            protocol_version: SHARE_PROTOCOL_VERSION,
            sid,
            token: muxdock_share_proto::ids::JoinToken::from_bytes([8; 32]),
        },
    )
    .await;
    assert_error(&mut bad, ProtocolErrorCode::InviteInvalid).await;
    let (_executor, _client_id) = join_bridge(&broker, &mut host, sid, &token).await;
    let mut second = broker.connect().await;
    send_control(
        &mut second,
        &ControlFrameV1::BridgeJoin {
            protocol_version: SHARE_PROTOCOL_VERSION,
            sid,
            token: token.clone(),
        },
    )
    .await;
    assert_error(&mut second, ProtocolErrorCode::RateLimited).await;

    // A terminal-room join token cannot cross into the bridge role.
    let (_terminal_host, terminal_sid, terminal_token) = open_terminal_room(&broker).await;
    let mut cross = broker.connect().await;
    send_control(
        &mut cross,
        &ControlFrameV1::BridgeJoin {
            protocol_version: SHARE_PROTOCOL_VERSION,
            sid: terminal_sid,
            token: terminal_token,
        },
    )
    .await;
    assert_error(&mut cross, ProtocolErrorCode::InvalidRole).await;

    // A normal terminal Join cannot authenticate into an Agent Bridge room.
    let mut wrong_role_join = broker.connect().await;
    send_control(
        &mut wrong_role_join,
        &ControlFrameV1::Join {
            protocol_version: SHARE_PROTOCOL_VERSION,
            sid,
            token: token.clone(),
        },
    )
    .await;
    assert_error(&mut wrong_role_join, ProtocolErrorCode::InvalidRole).await;
}

#[tokio::test]
async fn bridge_rejects_an_unbound_target_and_unexpected_control_role() {
    let broker = Broker::start().await;
    let (mut host, sid, token) = open_bridge(&broker).await;
    let (mut executor, _client_id) = join_bridge(&broker, &mut host, sid, &token).await;
    // A bound executor cannot open another room or impersonate the host role.
    executor
        .send(Message::Text(
            encode(&ControlFrameV1::BridgeOpen {
                protocol_version: SHARE_PROTOCOL_VERSION,
            })
            .unwrap()
            .into(),
        ))
        .await
        .unwrap();
    assert_error_then_close(&mut executor, ProtocolErrorCode::InvalidRole).await;

    // A request naming a different opaque ClientId is rejected at the broker;
    // it cannot be silently retargeted to the only executor.
    let (mut host, sid, token) = open_bridge(&broker).await;
    let (_executor, _client_id) = join_bridge(&broker, &mut host, sid, &token).await;
    let key = RoomKey::from_bytes([0x55; 32]);
    let frame = encrypted_request(
        &key,
        sid,
        ClientId::from_bytes([0x99; 16]),
        1,
        "wrong-target",
        "hello",
    );
    host.send(Message::Binary(frame.into())).await.unwrap();
    assert_error_then_close(&mut host, ProtocolErrorCode::UnknownRoom).await;
}

#[tokio::test]
async fn bridge_room_closes_when_host_or_executor_disconnects() {
    let broker = Broker::start().await;
    let (host, sid, token) = open_bridge(&broker).await;
    let mut host = host;
    let (executor, _client_id) = join_bridge(&broker, &mut host, sid, &token).await;
    drop(host);
    let mut executor = executor;
    assert!(
        matches!(recv_control(&mut executor).await, ControlFrameV1::Closed { sid: got, .. } if got == sid)
    );
}

#[tokio::test]
async fn executor_disconnect_returns_unknown_and_bridge_cannot_resume() {
    let broker = Broker::start().await;
    let (mut host, sid, token, resume_token) = open_bridge_with_resume_token(&broker).await;
    let (executor, client_id) = join_bridge(&broker, &mut host, sid, &token).await;
    let mut agent = HostSession::new(client_id, capabilities()).unwrap();
    let pending = request("lost-request", "before-disconnect");
    agent.begin(&pending).unwrap();
    drop(executor);

    assert!(matches!(
        recv_control(&mut host).await,
        ControlFrameV1::Closed { sid: got_sid, reason: muxdock_share_proto::error::RoomCloseReason::HostDisconnected }
            if got_sid == sid
    ));
    let Some(reply) = agent.disconnect() else {
        panic!("pending request becomes unknown")
    };
    assert_eq!(reply.request_id, "lost-request");
    assert_eq!(reply.run_id, "run-1");
    assert!(matches!(reply.outcome, ToolOutcome::Unknown));

    let mut resume = broker.connect().await;
    send_control(
        &mut resume,
        &ControlFrameV1::HostResume {
            protocol_version: SHARE_PROTOCOL_VERSION,
            sid,
            resume_token,
            last_terminal_seq: TerminalSeq::ZERO,
        },
    )
    .await;
    assert_error_then_close(&mut resume, ProtocolErrorCode::UnknownRoom).await;
}
