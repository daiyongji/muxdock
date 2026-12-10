use std::{
    collections::{HashMap, HashSet},
    env,
    error::Error as StdError,
    fs, io,
    net::{IpAddr, SocketAddr},
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};

use axum::{
    Router,
    body::Bytes,
    extract::State,
    http::{
        HeaderMap, HeaderName, HeaderValue, StatusCode,
        header::{
            CACHE_CONTROL, CONTENT_SECURITY_POLICY, CONTENT_TYPE, REFERRER_POLICY,
            X_CONTENT_TYPE_OPTIONS,
        },
    },
    response::IntoResponse,
    routing::{get, post},
};
use futures_util::{SinkExt, StreamExt};
use muxdock_broker::{config::BrokerConfig, server};
use muxdock_core::vt::{ScreenBuffer, ScreenSize, VtParser};
use muxdock_share_proto::{
    ATTACHMENT_CREDIT_MAX_CHUNKS, BULK_CHUNK_MAX_BYTES, SHARE_PROTOCOL_VERSION,
    control::{self, ControlFrameV1},
    error::AttachmentAbortReason,
    ids::{ClientId, RoomKey, SessionId, SnapshotId, TransferId},
    invite::{BrokerUrlPolicy, Invite, parse_broker_url},
    output_codec::OutputEncoderV1,
    payload::{
        AttachmentResultV1, RouteMetadataV1, SealedPayloadV1, SealedRoute, SenderId,
        SessionGitInfoV1, SessionMetadataV1, SessionSubscriptionUsageV1, SessionTargetKindV1,
        SessionUsageV1, TerminalSeq,
    },
    sealed::{self, Recipient, SequenceTracker},
    snapshot_codec::encode_snapshot,
};
use sha2::{Digest, Sha256};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::oneshot,
    task::JoinHandle,
    time::{self, Duration},
};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async, tungstenite::Message};
use url::{Url, form_urlencoded};

type LabResult<T> = Result<T, Box<dyn StdError + Send + Sync>>;
type HostSocket = WebSocketStream<MaybeTlsStream<TcpStream>>;

const LAB_HTML: &str = include_str!("../../web/lab.html");
const PREVIEW_HTML: &str = include_str!("../../web/index.html");
const APP_JS: &str = include_str!("../../web/app.js");
const STYLE_CSS: &str = include_str!("../../web/style.css");
const CSP: &str = "default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; style-src 'self'; connect-src 'self' wss: ws://127.0.0.1:* ws://localhost:*; img-src 'self' data:; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'none'";
const PERMISSIONS_POLICY: HeaderName = HeaderName::from_static("permissions-policy");
const PERMISSIONS_POLICY_VALUE: &str =
    "camera=(), microphone=(self), geolocation=(), payment=(), usb=()";
const BROKER_URL_ENV: &str = "MUXDOCK_WEB_LAB_BROKER_URL";
const WEB_LISTEN_ENV: &str = "MUXDOCK_WEB_LAB_LISTEN";
const PUBLIC_HOST_ENV: &str = "MUXDOCK_WEB_LAB_PUBLIC_HOST";
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(20);

#[derive(Clone)]
struct WebAssets {
    glue: Bytes,
    wasm: Bytes,
}

#[derive(Default)]
struct RouteSequences(HashMap<SealedRoute, u64>);

impl RouteSequences {
    fn next(&mut self, route: SealedRoute) -> LabResult<u64> {
        let current = self.0.entry(route).or_default();
        *current = current
            .checked_add(1)
            .ok_or_else(|| io::Error::other("host sealed route sequence exhausted"))?;
        Ok(*current)
    }
}

struct HostState {
    sid: SessionId,
    room_key: RoomKey,
    terminal: VtParser<ScreenBuffer>,
    terminal_seq: TerminalSeq,
    output_encoder: OutputEncoderV1,
    output_reset_pending: bool,
    outbound_sequences: RouteSequences,
    inbound_sequences: SequenceTracker,
    acknowledged: HashSet<ClientId>,
    attachment_credit_chunks: u32,
    attachments: HashMap<ClientId, IncomingAttachment>,
}

struct IncomingAttachment {
    transfer_id: TransferId,
    display_name: String,
    declared_size: u64,
    total_chunks: u32,
    next_chunk_index: u32,
    bytes: Vec<u8>,
    invalid_reason: Option<AttachmentAbortReason>,
}

impl HostState {
    fn new(sid: SessionId, room_key: RoomKey, attachment_credit_chunks: u32) -> Self {
        let mut terminal = VtParser::new(ScreenBuffer::new(ScreenSize { cols: 72, rows: 20 }));
        for index in 1..=32 {
            terminal
                .feed(format!("Restored browser-history fixture row {index:02}\r\n").as_bytes());
        }
        terminal.feed(
            concat!(
                "\x1b[2J\x1b[H",
                "\x1b[38;2;119;221;170mMuxDock Live Remote\x1b[0m",
                "  browser validation lab\r\n",
                "\r\n",
                "  Broker       real muxdock-broker WebSocket relay\r\n",
                "  Protocol     v7 control + sealed binary frames\r\n",
                "  Privacy      XChaCha20-Poly1305 end-to-end encryption\r\n",
                "  Terminal     native semantic snapshot restored by Rust/WASM\r\n",
                "  Input        browser -> encrypted ViewerInput -> native Host\r\n",
                "\r\n",
                "\x1b[38;2;137;180;250mDesktop:\x1b[0m click the input area and type.\r\n",
                "\x1b[38;2;137;180;250mMobile:\x1b[0m use the touch key row above the keyboard.\r\n",
                "\r\n",
                "\x1b[38;2;86;182;194m  ┌────────────┬──────────────────────────────┐\x1b[0m\r\n",
                "\x1b[38;2;86;182;194m  │\x1b[0m 项目       \x1b[38;2;86;182;194m│\x1b[0m 生产实测                     \x1b[38;2;86;182;194m│\x1b[0m\r\n",
                "\x1b[38;2;86;182;194m  ├────────────┼──────────────────────────────┤\x1b[0m\r\n",
                "\x1b[38;2;86;182;194m  │\x1b[0m 示例项     \x1b[38;2;86;182;194m│\x1b[0m \x1b[38;5;42m700\x1b[0m 件 / \x1b[38;2;229;192;123m正常\x1b[0m                \x1b[38;2;86;182;194m│\x1b[0m\r\n",
                "\x1b[38;2;86;182;194m  └────────────┴──────────────────────────────┘\x1b[0m\r\n",
                "\r\n",
                "Waiting for the browser snapshot acknowledgement...\r\n",
                "\r\n",
                "\x1b[38;2;246;193;119mmuxdock-web>\x1b[0m "
            )
            .as_bytes(),
        );
        if env::var_os("MUXDOCK_WEB_LAB_WIN32_ESCAPE").is_some() {
            terminal.feed(b"\x1b[?9001h");
        }
        Self {
            sid,
            room_key,
            terminal,
            // The fixture screen is the room's initial semantic state, not a
            // terminal event already observed by the broker. Its snapshot
            // boundary must therefore match a newly opened room at sequence 0.
            terminal_seq: TerminalSeq::ZERO,
            output_encoder: OutputEncoderV1::new(),
            output_reset_pending: true,
            outbound_sequences: RouteSequences::default(),
            inbound_sequences: SequenceTracker::default(),
            acknowledged: HashSet::new(),
            attachment_credit_chunks,
            attachments: HashMap::new(),
        }
    }

    async fn send_payload(
        &mut self,
        socket: &mut HostSocket,
        metadata: RouteMetadataV1,
        payload: SealedPayloadV1,
    ) -> LabResult<()> {
        let route_seq = self.outbound_sequences.next(metadata.route())?;
        let envelope = sealed::seal(
            &self.room_key,
            self.sid,
            SenderId::Host,
            route_seq,
            metadata,
            &payload,
        )?;
        let frame = sealed::encode(&envelope)?;
        socket.send(Message::Binary(frame.into())).await?;
        Ok(())
    }

    async fn send_session_info(&mut self, socket: &mut HostSocket) -> LabResult<()> {
        let now_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .and_then(|duration| i64::try_from(duration.as_secs()).ok())
            .unwrap_or(0);
        self.send_payload(
            socket,
            RouteMetadataV1::SessionInfo,
            SealedPayloadV1::SessionInfo {
                title: "Local browser Joiner validation".to_owned(),
                tool: "Claude Code".to_owned(),
                metadata: Box::new(SessionMetadataV1 {
                    project_path: "D:\\git\\muxdock".to_owned(),
                    host_label: "local test broker".to_owned(),
                    target_kind: SessionTargetKindV1::Local,
                    model: Some("claude-opus-4-8".to_owned()),
                    effort: Some("high".to_owned()),
                    git: Some(SessionGitInfoV1 {
                        branch: "main".to_owned(),
                        dirty: true,
                        changed: 3,
                        staged: 1,
                        insertions: 18,
                        deletions: 4,
                        ahead: 2,
                        behind: 0,
                        worktree: None,
                    }),
                    usage: Some(SessionUsageV1 {
                        used_tokens: 42_000,
                        limit_tokens: 200_000,
                    }),
                    subscription: Some(SessionSubscriptionUsageV1 {
                        five_hour_pct: Some(23.5),
                        week_pct: Some(61.0),
                        five_hour_resets_at: Some(now_secs + 3 * 3_600 + 44 * 60),
                        week_resets_at: Some(now_secs + 6 * 86_400 + 15 * 3_600),
                    }),
                }),
            },
        )
        .await
    }

    async fn send_snapshot(
        &mut self,
        socket: &mut HostSocket,
        client_id: ClientId,
    ) -> LabResult<()> {
        let snapshot = self.terminal.export_terminal_bootstrap(self.terminal_seq)?;
        // ADR-0257: the joiner decodes from the first output after this cut.
        self.output_reset_pending = true;
        let encoded = encode_snapshot(&snapshot)?;
        let descriptor = encoded.descriptor();
        let snapshot_id = SnapshotId::generate()?;
        let total_chunks = descriptor.total_chunks()?;

        self.send_payload(
            socket,
            RouteMetadataV1::TerminalSnapshotBegin {
                snapshot_id,
                target_client_id: client_id,
                base_terminal_seq: self.terminal_seq,
                format_version: descriptor.format_version,
                compressed_size: descriptor.compressed_size,
            },
            SealedPayloadV1::TerminalSnapshotBegin {
                snapshot_id,
                base_terminal_seq: self.terminal_seq,
                format_version: descriptor.format_version,
                compressed_size: descriptor.compressed_size,
                decoded_size: descriptor.decoded_size,
                sha256: descriptor.sha256,
            },
        )
        .await?;

        for chunk in encoded.chunks() {
            let plaintext_len = u32::try_from(chunk.bytes.len())?;
            self.send_payload(
                socket,
                RouteMetadataV1::TerminalSnapshotChunk {
                    snapshot_id,
                    target_client_id: client_id,
                    chunk_index: chunk.index,
                    plaintext_len,
                },
                SealedPayloadV1::TerminalSnapshotChunk {
                    snapshot_id,
                    chunk_index: chunk.index,
                    bytes: chunk.bytes.to_vec(),
                },
            )
            .await?;
        }

        self.send_payload(
            socket,
            RouteMetadataV1::TerminalSnapshotFinish {
                snapshot_id,
                target_client_id: client_id,
                total_chunks,
            },
            SealedPayloadV1::TerminalSnapshotFinish {
                snapshot_id,
                total_chunks,
            },
        )
        .await
    }

    async fn send_output(&mut self, socket: &mut HostSocket, bytes: &[u8]) -> LabResult<()> {
        if bytes.is_empty() {
            return Ok(());
        }
        let next = self
            .terminal_seq
            .get()
            .checked_add(1)
            .ok_or_else(|| io::Error::other("host terminal sequence exhausted"))?;
        self.terminal_seq = TerminalSeq::new(next);
        self.terminal.feed(bytes);
        let reset = std::mem::take(&mut self.output_reset_pending);
        let encoded = self.output_encoder.encode(bytes, reset)?;
        let plaintext_len = u32::try_from(encoded.bytes.len())?;
        self.send_payload(
            socket,
            RouteMetadataV1::HostOutput {
                terminal_seq: self.terminal_seq,
                plaintext_len,
            },
            SealedPayloadV1::HostOutput {
                terminal_seq: self.terminal_seq,
                reset: encoded.reset,
                decoded_len: encoded.decoded_len,
                bytes: encoded.bytes,
            },
        )
        .await?;
        eprintln!(
            r#"{{"event":"web_lab_output_sent","bytes":{},"terminal_seq":{}}}"#,
            bytes.len(),
            self.terminal_seq.get()
        );
        Ok(())
    }

    async fn handle_viewer_input(
        &mut self,
        socket: &mut HostSocket,
        bytes: &[u8],
    ) -> LabResult<()> {
        eprintln!(
            r#"{{"event":"web_lab_input_received","bytes":{}}}"#,
            bytes.len()
        );
        if bytes == b"\x1b" {
            // A quiet terminal need not echo Escape. In mode 9001 a
            // bare byte is ignored, as with a real ConPTY Host.
            eprintln!(
                r#"{{"event":"web_lab_bare_escape","win32_mode":{}}}"#,
                self.terminal.sink().modes().win32_input_mode
            );
            return Ok(());
        }
        if self.terminal.sink().modes().win32_input_mode
            && bytes == b"\x1b[27;1;27;1;0;1_\x1b[27;1;27;0;0;1_"
        {
            eprintln!(r#"{{"event":"web_lab_win32_escape_received"}}"#);
            return self
                .send_output(socket, b"\r\nwin32 Escape received\r\n")
                .await;
        }
        let submitted = bytes.contains(&b'\r');
        self.send_output(socket, bytes).await?;
        if submitted {
            self.send_output(
                socket,
                b"\r\n\x1b[38;2;119;221;170mround trip verified\x1b[0m\r\n\x1b[38;2;246;193;119mmuxdock-web>\x1b[0m ",
            )
            .await?;
        }
        Ok(())
    }

    async fn handle_binary(&mut self, socket: &mut HostSocket, frame: &[u8]) -> LabResult<()> {
        let envelope = sealed::decode(frame)?;
        let sender = envelope.sender;
        let payload = sealed::open(
            &self.room_key,
            self.sid,
            Recipient::Host,
            &mut self.inbound_sequences,
            &envelope,
        )?;
        let SenderId::Joiner(client_id) = sender else {
            return Err(io::Error::other("broker reflected a host frame to the host").into());
        };
        match payload {
            SealedPayloadV1::TerminalSnapshotAck { .. } => {
                eprintln!(r#"{{"event":"web_lab_snapshot_ack_received"}}"#);
                if self.acknowledged.insert(client_id) {
                    self.send_output(
                        socket,
                        b"\r\n\x1b[38;2;119;221;170mOK: browser ACK reached the native Host through the broker.\x1b[0m\r\n\x1b[38;2;246;193;119mmuxdock-web>\x1b[0m ",
                    )
                    .await?;
                }
            }
            SealedPayloadV1::ViewerInput { bytes } => {
                self.handle_viewer_input(socket, &bytes).await?;
            }
            SealedPayloadV1::AttachmentOffer {
                transfer_id,
                declared_size,
                display_name,
                ..
            } => {
                self.handle_attachment_offer(
                    socket,
                    client_id,
                    transfer_id,
                    declared_size,
                    display_name,
                )
                .await?;
            }
            SealedPayloadV1::AttachmentChunk {
                transfer_id,
                chunk_index,
                bytes,
            } => {
                self.handle_attachment_chunk(socket, client_id, transfer_id, chunk_index, bytes)
                    .await?;
            }
            SealedPayloadV1::AttachmentFinish {
                transfer_id,
                total_size,
                total_chunks,
                sha256,
            } => {
                self.handle_attachment_finish(
                    socket,
                    client_id,
                    transfer_id,
                    total_size,
                    total_chunks,
                    sha256,
                )
                .await?;
            }
            SealedPayloadV1::SessionInfo { .. }
            | SealedPayloadV1::HostOutput { .. }
            | SealedPayloadV1::TerminalResize { .. }
            | SealedPayloadV1::TerminalSnapshotBegin { .. }
            | SealedPayloadV1::TerminalSnapshotChunk { .. }
            | SealedPayloadV1::TerminalSnapshotFinish { .. }
            | SealedPayloadV1::AttachmentAck { .. }
            | SealedPayloadV1::AttachmentResult { .. }
            | SealedPayloadV1::FileFetchRequest { .. }
            | SealedPayloadV1::FileFetchResponse { .. }
            | SealedPayloadV1::ExecutionCapabilities { .. }
            | SealedPayloadV1::ExecutionRequest { .. }
            | SealedPayloadV1::ExecutionEvent { .. }
            | SealedPayloadV1::CapabilityRequest { .. }
            | SealedPayloadV1::CapabilityEvent { .. }
            | SealedPayloadV1::TranscriptRequest { .. }
            | SealedPayloadV1::TranscriptResponse { .. } => {
                return Err(io::Error::other(
                    "browser sent an encrypted payload for the wrong role",
                )
                .into());
            }
        }
        Ok(())
    }

    async fn handle_attachment_offer(
        &mut self,
        socket: &mut HostSocket,
        client_id: ClientId,
        transfer_id: TransferId,
        declared_size: u64,
        display_name: String,
    ) -> LabResult<()> {
        if self.attachments.contains_key(&client_id) {
            return Err(io::Error::other("browser offered overlapping attachments").into());
        }
        let capacity = usize::try_from(declared_size)
            .map_err(|_| io::Error::other("attachment size cannot fit in memory"))?;
        let total_chunks = u32::try_from(capacity.div_ceil(BULK_CHUNK_MAX_BYTES))
            .map_err(|_| io::Error::other("attachment has too many chunks"))?;
        let display_name = sanitize_attachment_name(&display_name);
        self.attachments.insert(
            client_id,
            IncomingAttachment {
                transfer_id,
                display_name,
                declared_size,
                total_chunks,
                next_chunk_index: 0,
                bytes: Vec::with_capacity(capacity),
                invalid_reason: None,
            },
        );
        eprintln!(
            r#"{{"event":"web_lab_attachment_offered","bytes":{declared_size},"chunks":{total_chunks}}}"#
        );
        self.send_attachment_ack(
            socket,
            client_id,
            transfer_id,
            0,
            self.attachment_credit_chunks.min(total_chunks),
        )
        .await
    }

    async fn handle_attachment_chunk(
        &mut self,
        socket: &mut HostSocket,
        client_id: ClientId,
        transfer_id: TransferId,
        chunk_index: u32,
        chunk: Vec<u8>,
    ) -> LabResult<()> {
        let (next_chunk_index, credit_chunks, received_bytes) = {
            let attachment = self
                .attachments
                .get_mut(&client_id)
                .ok_or_else(|| io::Error::other("browser sent a chunk without an offer"))?;
            if attachment.transfer_id != transfer_id {
                return Err(io::Error::other("browser changed attachment transfer ID").into());
            }
            let remaining = usize::try_from(
                attachment
                    .declared_size
                    .saturating_sub(u64::try_from(attachment.bytes.len()).unwrap_or(u64::MAX)),
            )
            .unwrap_or(0);
            let expected_len = remaining.min(BULK_CHUNK_MAX_BYTES);
            if chunk_index != attachment.next_chunk_index || chunk.len() != expected_len {
                attachment
                    .invalid_reason
                    .get_or_insert(AttachmentAbortReason::InvalidChunk);
            }
            if chunk.len() <= remaining {
                attachment.bytes.extend_from_slice(&chunk);
            }
            attachment.next_chunk_index = attachment
                .next_chunk_index
                .checked_add(1)
                .ok_or_else(|| io::Error::other("attachment chunk sequence is exhausted"))?;
            (
                attachment.next_chunk_index,
                self.attachment_credit_chunks.min(
                    attachment
                        .total_chunks
                        .saturating_sub(attachment.next_chunk_index),
                ),
                attachment.bytes.len(),
            )
        };
        eprintln!(r#"{{"event":"web_lab_attachment_chunk","received_bytes":{received_bytes}}}"#);
        self.send_attachment_ack(
            socket,
            client_id,
            transfer_id,
            next_chunk_index,
            credit_chunks,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn handle_attachment_finish(
        &mut self,
        socket: &mut HostSocket,
        client_id: ClientId,
        transfer_id: TransferId,
        total_size: u64,
        total_chunks: u32,
        sha256: [u8; 32],
    ) -> LabResult<()> {
        let attachment = self
            .attachments
            .remove(&client_id)
            .ok_or_else(|| io::Error::other("browser finished an unknown attachment"))?;
        if attachment.transfer_id != transfer_id {
            return Err(io::Error::other("browser finished the wrong attachment").into());
        }
        let computed_sha: [u8; 32] = Sha256::digest(&attachment.bytes).into();
        let reason = attachment.invalid_reason.or_else(|| {
            (total_size != attachment.declared_size
                || total_chunks != attachment.total_chunks
                || attachment.next_chunk_index != attachment.total_chunks
                || u64::try_from(attachment.bytes.len()).ok() != Some(attachment.declared_size))
            .then_some(AttachmentAbortReason::InvalidMetadata)
        });
        let reason = reason.or_else(|| {
            (computed_sha != sha256).then_some(AttachmentAbortReason::IntegrityMismatch)
        });
        if let Some(reason) = reason {
            self.send_attachment_result(
                socket,
                client_id,
                transfer_id,
                AttachmentResultV1::Rejected { reason },
            )
            .await?;
            eprintln!(r#"{{"event":"web_lab_attachment_rejected","reason":"{reason:?}"}}"#);
            return Ok(());
        }

        let reference = format!("@.muxdock/upload/{}", attachment.display_name);
        self.send_attachment_result(
            socket,
            client_id,
            transfer_id,
            AttachmentResultV1::Accepted {
                reference: reference.clone(),
            },
        )
        .await?;
        let output = format!(
            "\r\n\x1b[38;2;119;221;170mattachment verified\x1b[0m  {reference} ({} bytes)\r\n\x1b[38;2;246;193;119mmuxdock-web>\x1b[0m ",
            attachment.declared_size
        );
        self.send_output(socket, output.as_bytes()).await?;
        eprintln!(
            r#"{{"event":"web_lab_attachment_accepted","bytes":{}}}"#,
            attachment.declared_size
        );
        Ok(())
    }

    async fn send_attachment_ack(
        &mut self,
        socket: &mut HostSocket,
        client_id: ClientId,
        transfer_id: TransferId,
        next_chunk_index: u32,
        credit_chunks: u32,
    ) -> LabResult<()> {
        self.send_payload(
            socket,
            RouteMetadataV1::AttachmentAck {
                transfer_id,
                client_id,
                next_chunk_index,
                credit_chunks,
            },
            SealedPayloadV1::AttachmentAck {
                transfer_id,
                next_chunk_index,
                credit_chunks,
            },
        )
        .await
    }

    async fn send_attachment_result(
        &mut self,
        socket: &mut HostSocket,
        client_id: ClientId,
        transfer_id: TransferId,
        result: AttachmentResultV1,
    ) -> LabResult<()> {
        self.send_payload(
            socket,
            RouteMetadataV1::AttachmentResult {
                transfer_id,
                client_id,
            },
            SealedPayloadV1::AttachmentResult {
                transfer_id,
                result,
            },
        )
        .await
    }
}

fn sanitize_attachment_name(name: &str) -> String {
    let basename = name
        .rsplit(['/', '\\'])
        .find(|part| !part.is_empty())
        .unwrap_or("attachment");
    let sanitized: String = basename
        .chars()
        .map(|character| {
            if character.is_control()
                || matches!(
                    character,
                    '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*'
                )
            {
                '_'
            } else {
                character
            }
        })
        .collect();
    let sanitized = sanitized.trim_matches([' ', '.']);
    if sanitized.is_empty() {
        "attachment".to_owned()
    } else {
        sanitized.to_owned()
    }
}

#[tokio::main]
async fn main() -> LabResult<()> {
    // Match the desktop app: this graph can enable both AWS-LC and ring, so
    // Rustls needs a process-wide choice before the optional WSS connection.
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let assets = load_web_assets()?;

    let mut broker_shutdown_sender = None;
    let mut broker_task = None;
    let (broker_url, broker_policy) = if let Some(encoded) = env::var_os(BROKER_URL_ENV) {
        let encoded = encoded
            .into_string()
            .map_err(|_| io::Error::other(format!("{BROKER_URL_ENV} must be valid UTF-8")))?;
        let url = parse_broker_url(&encoded, BrokerUrlPolicy::Production)?;
        (url.to_string(), BrokerUrlPolicy::Production)
    } else {
        let broker_listener = TcpListener::bind("127.0.0.1:0").await?;
        let broker_address = broker_listener.local_addr()?;
        let broker_url = format!("ws://{broker_address}/ws");
        let mut broker_config = BrokerConfig::default();
        broker_config.server.listen = broker_address;
        broker_config.server.public_ws_url.clone_from(&broker_url);
        let (shutdown_sender, shutdown_receiver) = oneshot::channel();
        broker_shutdown_sender = Some(shutdown_sender);
        broker_task = Some(tokio::spawn(server::serve_with_shutdown(
            broker_listener,
            broker_config,
            async move {
                let _ = shutdown_receiver.await;
            },
        )));
        (broker_url, BrokerUrlPolicy::LoopbackDevelopment)
    };

    let (host_socket, sid, token, attachment_credit_chunks) = open_host(&broker_url).await?;
    let room_key = RoomKey::generate()?;
    let invite = Invite::new(
        Url::parse(&broker_url)?,
        sid,
        token,
        room_key.clone(),
        Some("Local Web Lab".to_owned()),
        broker_policy,
    )?;

    let web_listen = env::var(WEB_LISTEN_ENV)
        .unwrap_or_else(|_| "127.0.0.1:0".to_owned())
        .parse::<SocketAddr>()?;
    let web_listener = TcpListener::bind(web_listen).await?;
    let web_address = web_listener.local_addr()?;
    let app = web_router(assets);
    let (web_shutdown_sender, web_shutdown_receiver) = oneshot::channel();
    let web_task = tokio::spawn(async move {
        axum::serve(web_listener, app)
            .with_graceful_shutdown(async move {
                let _ = web_shutdown_receiver.await;
            })
            .await
    });

    let invite_string = invite.to_invite_string();
    let mut fragment = form_urlencoded::Serializer::new(String::new());
    fragment.append_pair("invite", invite_string.expose_secret());
    let page_origin = page_origin(web_address)?;
    let fragment = fragment.finish();
    let page_url = format!("{page_origin}/#{fragment}");
    let preview_url = format!("{page_origin}/preview#{fragment}");
    eprintln!("MuxDock browser lab ready");
    eprintln!("WEB_LAB_URL={page_url}");
    eprintln!("WEB_PREVIEW_URL={preview_url}");
    eprintln!("The bearer invite is present only in the URL fragment.");
    if !web_address.ip().is_loopback() {
        eprintln!(
            "WARNING: the LAN HTTP page is for non-sensitive device validation only; production hosting requires HTTPS."
        );
    }

    let mut host_task: JoinHandle<LabResult<()>> = tokio::spawn(run_host(
        host_socket,
        HostState::new(sid, room_key, attachment_credit_chunks),
    ));
    tokio::select! {
        result = &mut host_task => result??,
        result = tokio::signal::ctrl_c() => result?,
    }

    host_task.abort();
    let _ = web_shutdown_sender.send(());
    if let Some(shutdown_sender) = broker_shutdown_sender {
        let _ = shutdown_sender.send(());
    }
    web_task.await??;
    if let Some(task) = broker_task {
        task.await??;
    }
    Ok(())
}

fn page_origin(address: SocketAddr) -> LabResult<String> {
    let host = match env::var(PUBLIC_HOST_ENV) {
        Ok(host) => {
            let host = host.trim();
            if host.is_empty()
                || host.contains('/')
                || host.contains('@')
                || host.contains('#')
                || host.contains('?')
            {
                return Err(io::Error::other(format!(
                    "{PUBLIC_HOST_ENV} must contain only a hostname or IP address"
                ))
                .into());
            }
            match host.parse::<IpAddr>() {
                Ok(IpAddr::V6(_)) => format!("[{host}]"),
                _ => host.to_owned(),
            }
        }
        Err(env::VarError::NotPresent) if address.ip().is_unspecified() => {
            return Err(io::Error::other(format!(
                "{PUBLIC_HOST_ENV} is required when {WEB_LISTEN_ENV} uses an unspecified address"
            ))
            .into());
        }
        Err(env::VarError::NotPresent) => address.ip().to_string(),
        Err(env::VarError::NotUnicode(_)) => {
            return Err(io::Error::other(format!("{PUBLIC_HOST_ENV} must be valid UTF-8")).into());
        }
    };
    Ok(format!("http://{host}:{}", address.port()))
}

fn load_web_assets() -> LabResult<WebAssets> {
    let package_dir = env::var_os("MUXDOCK_WEB_PKG_DIR").map_or_else(
        || PathBuf::from("crates/muxdock-web-core/web/pkg"),
        PathBuf::from,
    );
    let glue = fs::read(package_dir.join("muxdock_web_core.js"))?;
    let wasm = fs::read(package_dir.join("muxdock_web_core_bg.wasm"))?;
    Ok(WebAssets {
        glue: Bytes::from(glue),
        wasm: Bytes::from(wasm),
    })
}

fn web_router(assets: WebAssets) -> Router {
    Router::new()
        .route("/", get(lab_index))
        .route("/preview", get(preview_index))
        .route("/app.js", get(app_js))
        .route("/style.css", get(style_css))
        .route("/pkg/muxdock_web_core.js", get(wasm_glue))
        .route("/pkg/muxdock_web_core_bg.wasm", get(wasm_binary))
        .route("/lab-events/input-sent", post(lab_input_sent))
        .route("/lab-events/output-applied", post(lab_output_applied))
        .route(
            "/lab-events/attachment-complete",
            post(lab_attachment_complete),
        )
        .route("/lab-events/browser-error", post(lab_browser_error))
        .with_state(assets)
}

async fn lab_input_sent() -> StatusCode {
    eprintln!(r#"{{"event":"web_lab_browser_input_sent"}}"#);
    StatusCode::NO_CONTENT
}

async fn lab_output_applied() -> StatusCode {
    eprintln!(r#"{{"event":"web_lab_browser_output_applied"}}"#);
    StatusCode::NO_CONTENT
}

async fn lab_attachment_complete() -> StatusCode {
    eprintln!(r#"{{"event":"web_lab_browser_attachment_complete"}}"#);
    StatusCode::NO_CONTENT
}

async fn lab_browser_error() -> StatusCode {
    eprintln!(r#"{{"event":"web_lab_browser_error"}}"#);
    StatusCode::NO_CONTENT
}

fn security_headers(content_type: &'static str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static(content_type));
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(CONTENT_SECURITY_POLICY, HeaderValue::from_static(CSP));
    headers.insert(REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    headers.insert(
        PERMISSIONS_POLICY,
        HeaderValue::from_static(PERMISSIONS_POLICY_VALUE),
    );
    headers
}

async fn lab_index() -> impl IntoResponse {
    (security_headers("text/html; charset=utf-8"), LAB_HTML)
}

async fn preview_index() -> impl IntoResponse {
    (security_headers("text/html; charset=utf-8"), PREVIEW_HTML)
}

async fn app_js() -> impl IntoResponse {
    (security_headers("text/javascript; charset=utf-8"), APP_JS)
}

async fn style_css() -> impl IntoResponse {
    (security_headers("text/css; charset=utf-8"), STYLE_CSS)
}

async fn wasm_glue(State(assets): State<WebAssets>) -> impl IntoResponse {
    (
        security_headers("text/javascript; charset=utf-8"),
        assets.glue,
    )
}

async fn wasm_binary(State(assets): State<WebAssets>) -> impl IntoResponse {
    (security_headers("application/wasm"), assets.wasm)
}

async fn open_host(
    broker_url: &str,
) -> LabResult<(
    HostSocket,
    SessionId,
    muxdock_share_proto::ids::JoinToken,
    u32,
)> {
    let (mut socket, response) = connect_async(broker_url).await?;
    if response.status().as_u16() != 101 {
        return Err(io::Error::other("test broker rejected the host WebSocket upgrade").into());
    }
    send_control(
        &mut socket,
        &ControlFrameV1::HostOpen {
            protocol_version: SHARE_PROTOCOL_VERSION,
            allow_input: true,
        },
    )
    .await?;
    loop {
        let message = socket
            .next()
            .await
            .ok_or_else(|| io::Error::other("test broker closed while opening the host"))??;
        match message {
            Message::Text(text) => match control::decode(text.as_bytes())? {
                ControlFrameV1::HostOpenOk {
                    sid,
                    token,
                    attachment_credit_chunks,
                    ..
                } => {
                    if !(1..=ATTACHMENT_CREDIT_MAX_CHUNKS).contains(&attachment_credit_chunks) {
                        return Err(io::Error::other(
                            "test broker advertised invalid attachment credit",
                        )
                        .into());
                    }
                    return Ok((socket, sid, token, attachment_credit_chunks));
                }
                ControlFrameV1::Ping => send_control(&mut socket, &ControlFrameV1::Pong).await?,
                _ => {}
            },
            Message::Ping(payload) => socket.send(Message::Pong(payload)).await?,
            Message::Close(_) => {
                return Err(io::Error::other("test broker closed while opening the host").into());
            }
            _ => {}
        }
    }
}

async fn run_host(mut socket: HostSocket, mut state: HostState) -> LabResult<()> {
    let mut heartbeat = time::interval_at(
        time::Instant::now() + HEARTBEAT_INTERVAL,
        HEARTBEAT_INTERVAL,
    );
    loop {
        tokio::select! {
            message = socket.next() => {
                let Some(message) = message else {
                    eprintln!(r#"{{"event":"web_lab_host_socket_ended"}}"#);
                    return Ok(());
                };
                match message? {
                    Message::Text(text) => match control::decode(text.as_bytes())? {
                        ControlFrameV1::ViewerJoined { sid, client_id } if sid == state.sid => {
                            eprintln!(r#"{{"event":"web_lab_viewer_joined"}}"#);
                            state.send_session_info(&mut socket).await?;
                            state.send_snapshot(&mut socket, client_id).await?;
                        }
                        ControlFrameV1::ViewerLeft { sid, client_id } if sid == state.sid => {
                            state.attachments.remove(&client_id);
                            eprintln!(r#"{{"event":"web_lab_viewer_left"}}"#);
                        }
                        ControlFrameV1::AttachmentAborted {
                            sid,
                            client_id,
                            transfer_id,
                            reason,
                        } if sid == state.sid => {
                            if state
                                .attachments
                                .get(&client_id)
                                .is_some_and(|attachment| attachment.transfer_id == transfer_id)
                            {
                                state.attachments.remove(&client_id);
                            }
                            eprintln!(
                                r#"{{"event":"web_lab_attachment_aborted","reason":"{reason:?}"}}"#
                            );
                        }
                        ControlFrameV1::Ping => {
                            send_control(&mut socket, &ControlFrameV1::Pong).await?;
                        }
                        ControlFrameV1::Closed { sid, reason } if sid == state.sid => {
                            eprintln!(
                                r#"{{"event":"web_lab_room_closed","reason":"{reason:?}"}}"#
                            );
                            return Ok(());
                        }
                        _ => {}
                    },
                    Message::Binary(frame) => state.handle_binary(&mut socket, &frame).await?,
                    Message::Ping(payload) => socket.send(Message::Pong(payload)).await?,
                    Message::Close(frame) => {
                        eprintln!(
                            r#"{{"event":"web_lab_host_websocket_closed","frame":"{frame:?}"}}"#
                        );
                        return Ok(());
                    }
                    Message::Pong(_) | Message::Frame(_) => {}
                }
            }
            _ = heartbeat.tick() => {
                send_control(&mut socket, &ControlFrameV1::Ping).await?;
            }
        }
    }
}

async fn send_control(socket: &mut HostSocket, frame: &ControlFrameV1) -> LabResult<()> {
    let encoded = control::encode(frame)?;
    socket.send(Message::Text(encoded.into())).await?;
    Ok(())
}
