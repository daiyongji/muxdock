use std::collections::VecDeque;

use muxdock_core::vt::{
    Attr, Cell, Color, ScreenBuffer, ScreenSize, ScrollbackViewportAnchor, VtParser,
};
use muxdock_share_proto::{
    ATTACHMENT_CREDIT_MAX_CHUNKS, ATTACHMENT_MAX_BYTES, BULK_CHUNK_MAX_BYTES,
    SHARE_PROTOCOL_VERSION,
    control::{self, ControlFrameV1, JoinerPhase},
    error::{AttachmentAbortReason, ProtocolErrorCode, RoomCloseReason},
    ids::{ClientId, SnapshotId, TransferId},
    invite::{BrokerUrlPolicy, Invite},
    output_codec::OutputDecoderV1,
    payload::{
        AttachmentKindV1, AttachmentResultV1, RouteMetadataV1, SealedPayloadV1, SealedRoute,
        SenderId, SessionMetadataV1, TerminalSeq,
    },
    sealed::{self, Recipient, SequenceTracker},
    snapshot_codec::{SnapshotDescriptorV1, SnapshotReassemblerV1, decode_snapshot},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use wasm_bindgen::prelude::*;

use crate::verify_compatibility;

const WEB_TERMINAL_DEFAULT_COLOR: i64 = -1;
const WEB_TERMINAL_RGB_TAG: i64 = 1 << 24;

/// Compact browser cell tuple: column, width, character, SGR flags,
/// foreground color, background color. Colors use -1 for terminal default,
/// 0..=255 for a palette index, and bit 24 plus RGB888 for truecolor.
type BrowserTerminalCell = (u16, u8, char, u16, i64, i64);

struct PendingSnapshot {
    snapshot_id: SnapshotId,
    base_terminal_seq: TerminalSeq,
    descriptor: SnapshotDescriptorV1,
    total_chunks: u32,
    reassembler: SnapshotReassemblerV1,
}

struct OutgoingAttachment {
    transfer_id: TransferId,
    display_name: String,
    data: Vec<u8>,
    sha256: [u8; 32],
    total_chunks: u32,
    sent_chunks: u32,
    acknowledged_chunks: u32,
    finish_sent: bool,
}

impl OutgoingAttachment {
    fn total_size(&self) -> u64 {
        u64::try_from(self.data.len()).unwrap_or(u64::MAX)
    }

    fn sent_bytes(&self) -> u64 {
        u64::from(self.sent_chunks)
            .saturating_mul(u64::try_from(BULK_CHUNK_MAX_BYTES).unwrap_or(u64::MAX))
            .min(self.total_size())
    }
}

#[derive(Default)]
struct BrowserTerminalViewport {
    anchor: ScrollbackViewportAnchor,
    scrollback_generation: u64,
    on_alt_screen: bool,
}

impl BrowserTerminalViewport {
    fn reset(&mut self, screen: &ScreenBuffer) {
        self.anchor = ScrollbackViewportAnchor::default();
        self.scrollback_generation = screen.scrollback_generation();
        self.on_alt_screen = screen.on_alt_screen();
    }

    const fn scroll_back(&self) -> u32 {
        self.anchor.scroll_back()
    }

    fn scroll_by(&mut self, screen: &ScreenBuffer, delta_rows: i32) -> bool {
        if self.on_alt_screen != screen.on_alt_screen() {
            self.reset(screen);
        }
        let max_scroll = u32::try_from(screen.scrollback_rows()).unwrap_or(u32::MAX);
        let before = self.scroll_back().min(max_scroll);
        let magnitude = delta_rows.unsigned_abs();
        let next = if delta_rows >= 0 {
            before.saturating_add(magnitude).min(max_scroll)
        } else {
            before.saturating_sub(magnitude)
        };
        self.anchor = ScrollbackViewportAnchor::new(next);
        self.scrollback_generation = screen.scrollback_generation();
        before != next
    }

    fn scroll_to_live(&mut self, screen: &ScreenBuffer) -> bool {
        let changed = self.scroll_back() != 0;
        self.reset(screen);
        changed
    }

    fn pin_after_output(&mut self, screen: &ScreenBuffer) {
        if self.on_alt_screen != screen.on_alt_screen() {
            self.reset(screen);
            return;
        }

        let generation = screen.scrollback_generation();
        let generation_delta = generation.saturating_sub(self.scrollback_generation);
        self.scrollback_generation = generation;
        let max_scroll = u32::try_from(screen.scrollback_rows()).unwrap_or(u32::MAX);
        let before = self.scroll_back();
        let delta = u32::try_from(generation_delta).unwrap_or(u32::MAX);
        let next = if before == 0 {
            0
        } else {
            before.saturating_add(delta).min(max_scroll)
        };
        let kept_exact_anchor =
            before <= max_scroll && (before == 0 || before.saturating_add(delta) <= max_scroll);
        self.anchor = if kept_exact_anchor {
            self.anchor.with_scroll_back(next)
        } else {
            ScrollbackViewportAnchor::new(next)
        };
    }

    const fn resize_anchor(&self) -> ScrollbackViewportAnchor {
        self.anchor
    }

    fn apply_resize(&mut self, anchor: ScrollbackViewportAnchor, screen: &ScreenBuffer) {
        self.anchor = anchor;
        self.scrollback_generation = screen.scrollback_generation();
        self.on_alt_screen = screen.on_alt_screen();
    }
}

/// Browser-facing owner of one protocol-v7 Joiner state machine.
///
/// JavaScript owns only the WebSocket and DOM lifecycle. Sensitive invite
/// parsing, authenticated framing, semantic snapshot restoration, terminal
/// continuation, and viewer-input sealing stay in the shared Rust core.
#[wasm_bindgen]
pub struct WebJoiner {
    invite: Invite,
    client_id: Option<ClientId>,
    inbound_sequences: SequenceTracker,
    terminal: Option<VtParser<ScreenBuffer>>,
    terminal_viewport: BrowserTerminalViewport,
    pending_snapshot: Option<PendingSnapshot>,
    terminal_seq: Option<TerminalSeq>,
    /// Starts awaiting a reset frame after every snapshot (ADR-0257).
    output_decoder: OutputDecoderV1,
    outbound_binary: VecDeque<Vec<u8>>,
    outbound_control: VecDeque<String>,
    snapshot_ack_seq: u64,
    viewer_input_seq: u64,
    attachment_offer_seq: u64,
    attachment_chunk_seq: u64,
    attachment_finish_seq: u64,
    attachment_credit_chunks: Option<u32>,
    outgoing_attachment: Option<OutgoingAttachment>,
    title: String,
    tool: String,
    metadata: Option<SessionMetadataV1>,
    ready: bool,
}

#[wasm_bindgen]
impl WebJoiner {
    /// Parse one production or explicit loopback-development invite.
    #[wasm_bindgen(constructor)]
    pub fn new(encoded_invite: &str) -> Result<Self, JsError> {
        let invite =
            Invite::parse_with_policy(encoded_invite, BrokerUrlPolicy::LoopbackDevelopment)
                .map_err(js_error)?;
        Ok(Self {
            invite,
            client_id: None,
            inbound_sequences: SequenceTracker::default(),
            terminal: None,
            terminal_viewport: BrowserTerminalViewport::default(),
            pending_snapshot: None,
            terminal_seq: None,
            output_decoder: OutputDecoderV1::awaiting_reset(),
            outbound_binary: VecDeque::new(),
            outbound_control: VecDeque::new(),
            snapshot_ack_seq: 0,
            viewer_input_seq: 0,
            attachment_offer_seq: 0,
            attachment_chunk_seq: 0,
            attachment_finish_seq: 0,
            attachment_credit_chunks: None,
            outgoing_attachment: None,
            title: String::new(),
            tool: String::new(),
            metadata: None,
            ready: false,
        })
    }

    /// Broker endpoint from the parsed invite. The room key is never exposed.
    #[wasm_bindgen(js_name = brokerUrl)]
    pub fn broker_url(&self) -> String {
        self.invite.broker_request_url().to_string()
    }

    /// Strict JSON Join control frame carrying the broker-visible capability.
    #[wasm_bindgen(js_name = joinControl)]
    pub fn join_control(&self) -> Result<String, JsError> {
        control::encode(&ControlFrameV1::Join {
            protocol_version: SHARE_PROTOCOL_VERSION,
            sid: self.invite.session_id(),
            token: self.invite.join_token().clone(),
        })
        .map_err(js_error)
    }

    /// Create the protocol heartbeat used by native Joiners every 20 seconds.
    // Keep this as an instance method in the JavaScript API so callers cannot
    // accidentally use a heartbeat before constructing and validating an invite.
    #[allow(clippy::unused_self)]
    #[wasm_bindgen(js_name = heartbeatControl)]
    pub fn heartbeat_control(&self) -> Result<String, JsError> {
        control::encode(&ControlFrameV1::Ping).map_err(js_error)
    }

    /// Consume one broker control frame and return a small non-secret UI event.
    // Keeping the exhaustive role/control match together makes wire review safer.
    #[allow(clippy::too_many_lines)]
    #[wasm_bindgen(js_name = handleControl)]
    pub fn handle_control(&mut self, text: &str) -> Result<String, JsError> {
        let frame = control::decode(text.as_bytes()).map_err(js_error)?;
        let action = match frame {
            ControlFrameV1::JoinOk {
                sid,
                client_id,
                attachment_credit_chunks,
            } => {
                self.require_sid(sid)?;
                if !(1..=ATTACHMENT_CREDIT_MAX_CHUNKS).contains(&attachment_credit_chunks) {
                    return Err(JsError::new(
                        "broker advertised an invalid attachment credit window",
                    ));
                }
                self.client_id = Some(client_id);
                self.attachment_credit_chunks = Some(attachment_credit_chunks);
                json!({ "kind": "joined", "message": "Broker accepted the Joiner" })
            }
            ControlFrameV1::PresenceChanged { sid, clients } => {
                self.require_sid(sid)?;
                let phase = self.client_id.and_then(|client_id| {
                    clients
                        .iter()
                        .find(|client| client.client_id == client_id)
                        .map(|client| client.phase)
                });
                match phase {
                    Some(JoinerPhase::Active) => {
                        self.ready = true;
                        json!({
                            "kind": "active",
                            "message": "Encrypted snapshot acknowledged; input is active"
                        })
                    }
                    Some(JoinerPhase::Bootstrapping) => json!({
                        "kind": "bootstrapping",
                        "message": "Receiving encrypted terminal snapshot"
                    }),
                    None => json!({ "kind": "presence", "message": "Presence updated" }),
                }
            }
            ControlFrameV1::Ping => {
                let pong = control::encode(&ControlFrameV1::Pong).map_err(js_error)?;
                self.outbound_control.push_back(pong);
                json!({ "kind": "ping", "message": "Broker heartbeat answered" })
            }
            ControlFrameV1::Pong => {
                json!({ "kind": "pong", "message": "Broker heartbeat is healthy" })
            }
            ControlFrameV1::Closed { sid, reason } => {
                self.require_sid(sid)?;
                self.ready = false;
                let retryable = reason == RoomCloseReason::HostDisconnected;
                let message = match reason {
                    RoomCloseReason::HostDisconnected => {
                        "Host is offline · waiting to reconnect".to_owned()
                    }
                    RoomCloseReason::HostReconnectTimeout => {
                        "Host did not reconnect before this room expired".to_owned()
                    }
                    _ => format!("Room closed: {reason:?}"),
                };
                json!({ "kind": "closed", "message": message, "retryable": retryable })
            }
            ControlFrameV1::Error { code }
                if is_attachment_protocol_error(code) && self.outgoing_attachment.is_some() =>
            {
                if let Some(attachment) = self.outgoing_attachment.take() {
                    json!({
                        "kind": "attachment_failed",
                        "message": attachment_protocol_error_message(code),
                        "name": attachment.display_name,
                        "completedBytes": attachment.sent_bytes(),
                        "totalBytes": attachment.total_size()
                    })
                } else {
                    json!({ "kind": "ignored", "message": "Stale attachment error ignored" })
                }
            }
            ControlFrameV1::Error { code } if is_attachment_protocol_error(code) => json!({
                "kind": "ignored",
                "message": "Stale attachment protocol error ignored"
            }),
            ControlFrameV1::Error { code } => {
                self.ready = false;
                let retryable = matches!(
                    code,
                    ProtocolErrorCode::HostUnavailable
                        | ProtocolErrorCode::RateLimited
                        | ProtocolErrorCode::HostCongested
                );
                let message = if code == ProtocolErrorCode::HostUnavailable {
                    "Host is offline · waiting to reconnect".to_owned()
                } else {
                    format!("Broker rejected the request: {code:?}")
                };
                json!({ "kind": "error", "message": message, "retryable": retryable })
            }
            ControlFrameV1::AttachmentAborted {
                sid,
                client_id,
                transfer_id,
                reason,
            } => {
                self.require_sid(sid)?;
                let belongs_to_joiner = self.client_id == Some(client_id);
                let matches_current = self
                    .outgoing_attachment
                    .as_ref()
                    .is_some_and(|attachment| attachment.transfer_id == transfer_id);
                if belongs_to_joiner && matches_current {
                    if let Some(attachment) = self.outgoing_attachment.take() {
                        json!({
                            "kind": "attachment_failed",
                            "message": attachment_abort_message(reason),
                            "name": attachment.display_name,
                            "completedBytes": attachment.sent_bytes(),
                            "totalBytes": attachment.total_size()
                        })
                    } else {
                        json!({ "kind": "ignored", "message": "Stale attachment abort ignored" })
                    }
                } else {
                    json!({ "kind": "ignored", "message": "Stale attachment abort ignored" })
                }
            }
            ControlFrameV1::ViewerJoined { sid, .. }
            | ControlFrameV1::ViewerLeft { sid, .. }
            | ControlFrameV1::ProbeOk { sid, .. }
            | ControlFrameV1::HostOpenOk { sid, .. }
            | ControlFrameV1::HostResumeOk { sid, .. }
            | ControlFrameV1::HostRotateInviteOk { sid, .. } => {
                self.require_sid(sid)?;
                json!({ "kind": "control", "message": "Control state updated" })
            }
            ControlFrameV1::BridgeOpen { .. }
            | ControlFrameV1::BridgeJoin { .. }
            | ControlFrameV1::HostOpen { .. }
            | ControlFrameV1::HostResume { .. }
            | ControlFrameV1::HostRotateInvite { .. }
            | ControlFrameV1::Join { .. }
            | ControlFrameV1::Probe { .. }
            | ControlFrameV1::HostClose { .. } => {
                json!({ "kind": "ignored", "message": "Unneeded control frame ignored" })
            }
        };
        action_json(&action)
    }

    /// Consume one opaque broker binary frame and advance the shared terminal.
    // Keep the exhaustive payload match together so browser wire coverage stays auditable.
    #[allow(clippy::too_many_lines)]
    #[wasm_bindgen(js_name = handleBinary)]
    pub fn handle_binary(&mut self, frame: &[u8]) -> Result<String, JsError> {
        let client_id = self
            .client_id
            .ok_or_else(|| JsError::new("binary frame arrived before join_ok"))?;
        let envelope = sealed::decode(frame).map_err(js_error)?;
        let payload = sealed::open(
            self.invite.room_key(),
            self.invite.session_id(),
            Recipient::Joiner(client_id),
            &mut self.inbound_sequences,
            &envelope,
        )
        .map_err(js_error)?;

        let action = match payload {
            SealedPayloadV1::SessionInfo {
                title,
                tool,
                metadata,
            } => {
                self.title = title;
                self.tool = tool;
                self.metadata = Some(*metadata);
                json!({ "kind": "session", "message": "Authenticated session metadata" })
            }
            SealedPayloadV1::TerminalSnapshotBegin {
                snapshot_id,
                base_terminal_seq,
                format_version,
                compressed_size,
                decoded_size,
                sha256,
            } => {
                if self.pending_snapshot.is_some() {
                    return Err(JsError::new("host started overlapping terminal snapshots"));
                }
                let descriptor = SnapshotDescriptorV1 {
                    format_version,
                    compressed_size,
                    decoded_size,
                    sha256,
                };
                let total_chunks = descriptor.total_chunks().map_err(js_error)?;
                let reassembler =
                    SnapshotReassemblerV1::new(descriptor, total_chunks).map_err(js_error)?;
                self.pending_snapshot = Some(PendingSnapshot {
                    snapshot_id,
                    base_terminal_seq,
                    descriptor,
                    total_chunks,
                    reassembler,
                });
                json!({ "kind": "snapshot_begin", "message": "Decrypting terminal snapshot" })
            }
            SealedPayloadV1::TerminalSnapshotChunk {
                snapshot_id,
                chunk_index,
                bytes,
            } => {
                let pending = self
                    .pending_snapshot
                    .as_mut()
                    .ok_or_else(|| JsError::new("snapshot chunk arrived before its header"))?;
                if pending.snapshot_id != snapshot_id {
                    return Err(JsError::new("snapshot chunk belongs to another snapshot"));
                }
                pending
                    .reassembler
                    .push(chunk_index, &bytes)
                    .map_err(js_error)?;
                json!({ "kind": "snapshot_chunk", "message": "Terminal snapshot chunk verified" })
            }
            SealedPayloadV1::TerminalSnapshotFinish {
                snapshot_id,
                total_chunks,
            } => {
                self.finish_snapshot(snapshot_id, total_chunks, client_id)?;
                json!({
                    "kind": "render",
                    "message": "Native terminal snapshot restored in WebAssembly"
                })
            }
            SealedPayloadV1::HostOutput {
                terminal_seq,
                reset,
                decoded_len,
                bytes,
            } => {
                self.advance_terminal_seq(terminal_seq)?;
                let bytes = self
                    .output_decoder
                    .decode(reset, decoded_len, &bytes)
                    .map_err(js_error)?;
                {
                    self.terminal_mut()?.feed(&bytes);
                }
                self.pin_terminal_viewport_after_output();
                json!({ "kind": "render", "message": "Authenticated host output applied" })
            }
            SealedPayloadV1::TerminalResize {
                terminal_seq,
                cols,
                rows,
            } => {
                self.advance_terminal_seq(terminal_seq)?;
                let viewport = self.terminal_viewport.resize_anchor();
                let resized_viewport = self
                    .terminal_mut()?
                    .sink_mut()
                    .resize_preserving_scrollback_view(ScreenSize { cols, rows }, viewport);
                self.apply_terminal_viewport_resize(resized_viewport);
                json!({ "kind": "render", "message": "Authenticated host resize applied" })
            }
            SealedPayloadV1::AttachmentAck {
                transfer_id,
                next_chunk_index,
                credit_chunks,
            } => self.handle_attachment_ack(transfer_id, next_chunk_index, credit_chunks),
            SealedPayloadV1::AttachmentResult {
                transfer_id,
                result,
            } => self.handle_attachment_result(transfer_id, result)?,
            SealedPayloadV1::AttachmentOffer { .. }
            | SealedPayloadV1::AttachmentChunk { .. }
            | SealedPayloadV1::AttachmentFinish { .. }
            | SealedPayloadV1::FileFetchRequest { .. }
            | SealedPayloadV1::FileFetchResponse { .. }
            | SealedPayloadV1::ExecutionCapabilities { .. }
            | SealedPayloadV1::ExecutionRequest { .. }
            | SealedPayloadV1::ExecutionEvent { .. } => json!({
                "kind": "unsupported",
                "message": "Host-to-browser file download is not available"
            }),
            SealedPayloadV1::CapabilityRequest { .. } | SealedPayloadV1::CapabilityEvent { .. } => {
                json!({
                    "kind": "unsupported",
                    "message": "Agent Bridge execution is not available in the browser preview"
                })
            }
            // The browser never asks for transcripts (ADR-0287).
            SealedPayloadV1::TranscriptResponse { .. } => json!({
                "kind": "unsupported",
                "message": "Session Connect transcripts are not read in the browser"
            }),
            SealedPayloadV1::TerminalSnapshotAck { .. }
            | SealedPayloadV1::ViewerInput { .. }
            | SealedPayloadV1::TranscriptRequest { .. } => {
                return Err(JsError::new("host sent a joiner-only encrypted payload"));
            }
        };
        action_json(&action)
    }

    /// Encode one text input event for the host-owned PTY's current input mode.
    #[wasm_bindgen(js_name = sendInput)]
    pub fn send_input(&mut self, text: &str) -> Result<Vec<u8>, JsError> {
        let win32_input_mode = self
            .terminal
            .as_ref()
            .is_some_and(|terminal| terminal.sink().modes().win32_input_mode);
        let bytes = muxdock_core::vt::paste::text_bytes(text, win32_input_mode);
        self.seal_input(&bytes)
    }

    /// Keep the local editable mirror identical to the text pasted to the Host.
    #[wasm_bindgen(js_name = normalizePasteText)]
    pub fn normalize_paste_text(&self, text: &str) -> String {
        let normalize_tabs = [
            muxdock_core::tool::ToolKind::ClaudeCode,
            muxdock_core::tool::ToolKind::Codex,
            muxdock_core::tool::ToolKind::OpenCode,
        ]
        .iter()
        .any(|tool| tool.display_name() == self.tool);
        muxdock_core::vt::paste::normalize_text(text, normalize_tabs)
    }

    /// Paste the viewer's clipboard using the authenticated host's input modes.
    #[wasm_bindgen(js_name = sendPaste)]
    pub fn send_paste(&mut self, text: &str) -> Result<Vec<u8>, JsError> {
        let modes = self
            .terminal
            .as_ref()
            .map(|terminal| terminal.sink().modes());
        let text = self.normalize_paste_text(text);
        let bytes = muxdock_core::vt::paste::encode(
            &text,
            modes.is_some_and(|modes| modes.bracketed_paste),
            modes.is_some_and(|modes| modes.win32_input_mode),
            false,
        );
        self.seal_input(&bytes)
    }

    /// Encode a logical Escape using the authenticated host terminal mode.
    #[wasm_bindgen(js_name = sendEscape)]
    pub fn send_escape(&mut self, control_state: u8) -> Result<Vec<u8>, JsError> {
        let win32_input_mode = self
            .terminal
            .as_ref()
            .is_some_and(|terminal| terminal.sink().modes().win32_input_mode);
        let bytes = muxdock_core::vt::input::escape_bytes(win32_input_mode, control_state);
        self.seal_input(&bytes)
    }

    /// Seal exact terminal key bytes, including escape/control sequences.
    #[wasm_bindgen(js_name = sendKey)]
    pub fn send_key(&mut self, bytes: &[u8]) -> Result<Vec<u8>, JsError> {
        self.seal_input(bytes)
    }

    /// Logical browser controls follow authenticated Host modes, including
    /// application-cursor menus and native Windows console input records.
    #[wasm_bindgen(js_name = sendNamedKey)]
    pub fn send_named_key(&mut self, name: &str, control_state: u8) -> Result<Vec<u8>, JsError> {
        let modes = self
            .terminal
            .as_ref()
            .map(|terminal| terminal.sink().modes());
        let bytes = muxdock_core::vt::input::named_key_bytes(
            name,
            modes.is_some_and(|modes| modes.win32_input_mode),
            modes.is_some_and(|modes| modes.cursor_keys_application),
            control_state,
        )
        .ok_or_else(|| JsError::new("unsupported terminal control"))?;
        self.seal_input(&bytes)
    }

    /// Start one encrypted browser-to-host attachment transfer.
    ///
    /// JavaScript keeps a queue of browser `File` handles and reads only the
    /// next item. The WASM core owns at most one byte buffer and advances it
    /// only when authenticated Host acknowledgements grant credit.
    #[wasm_bindgen(js_name = startAttachment)]
    pub fn start_attachment(
        &mut self,
        display_name: &str,
        mime: &str,
        is_image: bool,
        bytes: &[u8],
    ) -> Result<String, JsError> {
        if !self.ready {
            return Err(JsError::new(
                "attachment upload is disabled until bootstrap acknowledgement",
            ));
        }
        if self.attachment_credit_chunks.is_none() {
            return Err(JsError::new("attachment upload requires broker credit"));
        }
        if self.outgoing_attachment.is_some() {
            return Err(JsError::new("another attachment upload is already active"));
        }
        let total_size =
            u64::try_from(bytes.len()).map_err(|error| JsError::new(&error.to_string()))?;
        if total_size > ATTACHMENT_MAX_BYTES {
            return Err(JsError::new(&format!(
                "attachment exceeds the {} MiB limit",
                ATTACHMENT_MAX_BYTES / (1024 * 1024)
            )));
        }
        let display_name = sanitize_attachment_name(display_name);
        let mime = normalize_mime(mime)?;
        let transfer_id = TransferId::generate()
            .map_err(|_| JsError::new("could not generate an attachment transfer ID"))?;
        let total_chunks = attachment_total_chunks(bytes.len())?;
        let attachment = OutgoingAttachment {
            transfer_id,
            display_name: display_name.clone(),
            data: bytes.to_vec(),
            sha256: Sha256::digest(bytes).into(),
            total_chunks,
            sent_chunks: 0,
            acknowledged_chunks: 0,
            finish_sent: false,
        };
        self.queue_attachment_payload(
            RouteMetadataV1::AttachmentOffer {
                transfer_id,
                declared_size: total_size,
            },
            &SealedPayloadV1::AttachmentOffer {
                transfer_id,
                kind: if is_image {
                    AttachmentKindV1::Image
                } else {
                    AttachmentKindV1::File
                },
                declared_size: total_size,
                display_name: display_name.clone(),
                mime,
            },
        )
        .map_err(|error| JsError::new(&error))?;
        self.outgoing_attachment = Some(attachment);
        action_json(&json!({
            "kind": "attachment_started",
            "message": "Encrypted attachment offered to the Host",
            "name": display_name,
            "completedBytes": 0,
            "totalBytes": total_size,
            "phase": "waiting"
        }))
    }

    /// Take the next binary frame produced while handling an inbound event.
    #[wasm_bindgen(js_name = takeOutbound)]
    pub fn take_outbound(&mut self) -> Vec<u8> {
        self.outbound_binary.pop_front().unwrap_or_default()
    }

    /// Take the next control frame produced while handling an inbound event.
    #[wasm_bindgen(js_name = takeControl)]
    pub fn take_control(&mut self) -> String {
        self.outbound_control.pop_front().unwrap_or_default()
    }

    /// Move the browser-local viewport by retained terminal rows.
    ///
    /// Positive deltas reveal older history; negative deltas move toward the
    /// live tail. The Host PTY and every other Viewer remain unchanged.
    #[wasm_bindgen(js_name = scrollHistory)]
    pub fn scroll_history(&mut self, delta_rows: i32) -> bool {
        let Some(terminal) = &self.terminal else {
            return false;
        };
        self.terminal_viewport
            .scroll_by(terminal.sink(), delta_rows)
    }

    /// Return the browser-local viewport to the canonical live grid.
    #[wasm_bindgen(js_name = scrollHistoryToLive)]
    pub fn scroll_history_to_live(&mut self) -> bool {
        let Some(terminal) = &self.terminal else {
            return false;
        };
        self.terminal_viewport.scroll_to_live(terminal.sink())
    }

    /// Current bounded terminal viewport encoded for the DOM renderer.
    #[wasm_bindgen(js_name = renderState)]
    pub fn render_state(&self) -> Result<String, JsError> {
        let Some(terminal) = &self.terminal else {
            return action_json(&json!({
                "cols": 0,
                "rows": 0,
                "cursorRow": 0,
                "cursorCol": 0,
                "cursorVisible": false,
                "scrollBack": 0,
                "scrollbackRows": 0,
                "title": self.title,
                "tool": self.tool,
                "metadata": self.metadata.as_ref(),
                "lines": [],
                "cellRows": []
            }));
        };
        let screen = terminal.sink();
        let size = screen.size();
        let scrollback_rows = u32::try_from(screen.scrollback_rows()).unwrap_or(u32::MAX);
        let scroll_back = self.terminal_viewport.scroll_back().min(scrollback_rows);
        action_json(&json!({
            "cols": size.cols,
            "rows": size.rows,
            "cursorRow": screen.cursor_row(),
            "cursorCol": screen.cursor_col(),
            "cursorVisible": scroll_back == 0 && screen.cursor_visible(),
            "scrollBack": scroll_back,
            "scrollbackRows": scrollback_rows,
            "evictedRows": screen.eviction_counter(),
            "title": self.title,
            "tool": self.tool,
            "metadata": self.metadata.as_ref(),
            "lines": terminal_view_lines(screen, scroll_back),
            "cellRows": terminal_view_cell_rows(screen, scroll_back)
        }))
    }
}

fn terminal_view_cell_rows(
    screen: &ScreenBuffer,
    scroll_back: u32,
) -> Vec<Vec<BrowserTerminalCell>> {
    let size = screen.size();
    let scrollback_rows = screen.scrollback_rows();
    let effective_scroll = usize::try_from(scroll_back)
        .unwrap_or(usize::MAX)
        .min(scrollback_rows);
    let top = scrollback_rows.saturating_sub(effective_scroll);

    (0..usize::from(size.rows))
        .map(|viewport_row| {
            let buffer_row = top.saturating_add(viewport_row);
            if buffer_row < scrollback_rows {
                browser_terminal_row(screen.scrollback_row(buffer_row).iter().enumerate())
            } else {
                let live_row = buffer_row.saturating_sub(scrollback_rows);
                u16::try_from(live_row).map_or_else(
                    |_| Vec::new(),
                    |row| {
                        browser_terminal_row(
                            (0..size.cols)
                                .map(|column| (usize::from(column), screen.cell(row, column))),
                        )
                    },
                )
            }
        })
        .collect()
}

fn browser_terminal_row<'a>(
    cells: impl Iterator<Item = (usize, &'a Cell)>,
) -> Vec<BrowserTerminalCell> {
    let cells = cells.collect::<Vec<_>>();
    let rendered_columns = cells
        .iter()
        .rev()
        .find_map(|(column, cell)| {
            (cell.width != 0
                && (cell.ch != ' ' || cell.attr != Attr::default() || cell.link_id != 0))
                .then(|| column.saturating_add(usize::from(cell.width.max(1))))
        })
        .unwrap_or(0);

    cells
        .into_iter()
        .take_while(|(column, _)| *column < rendered_columns)
        .filter(|(_, cell)| cell.width != 0)
        .map(|(column, cell)| {
            (
                u16::try_from(column).unwrap_or(u16::MAX),
                cell.width.max(1),
                cell.ch,
                cell.attr.flags,
                browser_terminal_color(cell.attr.fg),
                browser_terminal_color(cell.attr.bg),
            )
        })
        .collect()
}

fn browser_terminal_color(color: Color) -> i64 {
    match color {
        Color::Default => WEB_TERMINAL_DEFAULT_COLOR,
        Color::Palette(index) => i64::from(index),
        Color::Rgb(red, green, blue) => {
            WEB_TERMINAL_RGB_TAG
                | (i64::from(red) << 16)
                | (i64::from(green) << 8)
                | i64::from(blue)
        }
    }
}

fn terminal_view_lines(screen: &ScreenBuffer, scroll_back: u32) -> Vec<String> {
    let size = screen.size();
    let scrollback_rows = screen.scrollback_rows();
    let effective_scroll = usize::try_from(scroll_back)
        .unwrap_or(usize::MAX)
        .min(scrollback_rows);
    let top = scrollback_rows.saturating_sub(effective_scroll);

    (0..usize::from(size.rows))
        .map(|viewport_row| {
            let buffer_row = top.saturating_add(viewport_row);
            if buffer_row < scrollback_rows {
                scrollback_row_text(screen, buffer_row)
            } else {
                let live_row = buffer_row.saturating_sub(scrollback_rows);
                u16::try_from(live_row).map_or_else(|_| String::new(), |row| screen.row_text(row))
            }
        })
        .collect()
}

fn scrollback_row_text(screen: &ScreenBuffer, row: usize) -> String {
    let mut text = String::new();
    for cell in screen.scrollback_row(row).iter() {
        if cell.width != 0 {
            text.push(cell.ch);
        }
    }
    let trimmed_len = text.trim_end_matches(' ').len();
    text.truncate(trimmed_len);
    text
}

impl WebJoiner {
    fn pin_terminal_viewport_to_live(&mut self) {
        if let Some(terminal) = &self.terminal {
            self.terminal_viewport.reset(terminal.sink());
        }
    }

    fn pin_terminal_viewport_after_output(&mut self) {
        if let Some(terminal) = &self.terminal {
            self.terminal_viewport.pin_after_output(terminal.sink());
        }
    }

    fn apply_terminal_viewport_resize(&mut self, viewport: ScrollbackViewportAnchor) {
        if let Some(terminal) = &self.terminal {
            self.terminal_viewport
                .apply_resize(viewport, terminal.sink());
        }
    }

    fn require_sid(&self, sid: muxdock_share_proto::ids::SessionId) -> Result<(), JsError> {
        if sid == self.invite.session_id() {
            Ok(())
        } else {
            Err(JsError::new("broker control frame belongs to another room"))
        }
    }

    fn finish_snapshot(
        &mut self,
        snapshot_id: SnapshotId,
        total_chunks: u32,
        client_id: ClientId,
    ) -> Result<(), JsError> {
        let pending = self
            .pending_snapshot
            .take()
            .ok_or_else(|| JsError::new("snapshot finished before it began"))?;
        if pending.snapshot_id != snapshot_id || pending.total_chunks != total_chunks {
            return Err(JsError::new("terminal snapshot boundary is invalid"));
        }
        let compressed = pending.reassembler.finish().map_err(js_error)?;
        let snapshot = decode_snapshot(&compressed, pending.descriptor).map_err(js_error)?;
        let (base_terminal_seq, terminal) =
            VtParser::<ScreenBuffer>::import_terminal_bootstrap(snapshot).map_err(js_error)?;
        if base_terminal_seq != pending.base_terminal_seq {
            return Err(JsError::new(
                "restored terminal sequence does not match snapshot",
            ));
        }
        self.terminal_seq = Some(base_terminal_seq);
        self.terminal = Some(terminal);
        self.output_decoder = OutputDecoderV1::awaiting_reset();
        self.pin_terminal_viewport_to_live();

        let route_seq = next_sequence(&mut self.snapshot_ack_seq)?;
        let metadata = RouteMetadataV1::TerminalSnapshotAck {
            snapshot_id,
            base_terminal_seq,
        };
        let payload = SealedPayloadV1::TerminalSnapshotAck {
            snapshot_id,
            base_terminal_seq,
        };
        let envelope = sealed::seal(
            self.invite.room_key(),
            self.invite.session_id(),
            SenderId::Joiner(client_id),
            route_seq,
            metadata,
            &payload,
        )
        .map_err(js_error)?;
        self.outbound_binary
            .push_back(sealed::encode(&envelope).map_err(js_error)?);
        Ok(())
    }

    fn advance_terminal_seq(&mut self, received: TerminalSeq) -> Result<(), JsError> {
        let previous = self
            .terminal_seq
            .ok_or_else(|| JsError::new("terminal event arrived before bootstrap"))?;
        if previous.get().checked_add(1) != Some(received.get()) {
            return Err(JsError::new("terminal stream is out of order"));
        }
        self.terminal_seq = Some(received);
        Ok(())
    }

    fn terminal_mut(&mut self) -> Result<&mut VtParser<ScreenBuffer>, JsError> {
        self.terminal
            .as_mut()
            .ok_or_else(|| JsError::new("terminal output arrived before bootstrap"))
    }

    fn seal_input(&mut self, bytes: &[u8]) -> Result<Vec<u8>, JsError> {
        if !self.ready {
            return Err(JsError::new(
                "viewer input is disabled until bootstrap acknowledgement",
            ));
        }
        if bytes.is_empty() {
            return Err(JsError::new("viewer input cannot be empty"));
        }
        let client_id = self
            .client_id
            .ok_or_else(|| JsError::new("viewer input requires an assigned client id"))?;
        let plaintext_len =
            u32::try_from(bytes.len()).map_err(|error| JsError::new(&error.to_string()))?;
        let route_seq = next_sequence(&mut self.viewer_input_seq)?;
        let payload = SealedPayloadV1::ViewerInput {
            bytes: bytes.to_vec(),
        };
        let envelope = sealed::seal(
            self.invite.room_key(),
            self.invite.session_id(),
            SenderId::Joiner(client_id),
            route_seq,
            RouteMetadataV1::ViewerInput { plaintext_len },
            &payload,
        )
        .map_err(js_error)?;
        sealed::encode(&envelope).map_err(js_error)
    }

    fn handle_attachment_ack(
        &mut self,
        transfer_id: TransferId,
        next_chunk_index: u32,
        credit_chunks: u32,
    ) -> Value {
        let Some(mut attachment) = self.outgoing_attachment.take() else {
            return json!({
                "kind": "attachment_failed",
                "message": "Host acknowledged an unknown attachment"
            });
        };
        let result = self.queue_attachment_window(
            &mut attachment,
            transfer_id,
            next_chunk_index,
            credit_chunks,
        );
        match result {
            Ok(()) => {
                let phase = if attachment.finish_sent {
                    "processing"
                } else {
                    "sending"
                };
                let action = json!({
                    "kind": "attachment_progress",
                    "message": if attachment.finish_sent {
                        "Host is staging the encrypted attachment"
                    } else {
                        "Sending encrypted attachment chunks"
                    },
                    "name": attachment.display_name.clone(),
                    "completedBytes": attachment.sent_bytes(),
                    "totalBytes": attachment.total_size(),
                    "phase": phase
                });
                self.outgoing_attachment = Some(attachment);
                action
            }
            Err(message) => json!({
                "kind": "attachment_failed",
                "message": message,
                "name": attachment.display_name.clone(),
                "completedBytes": attachment.sent_bytes(),
                "totalBytes": attachment.total_size()
            }),
        }
    }

    fn queue_attachment_window(
        &mut self,
        attachment: &mut OutgoingAttachment,
        transfer_id: TransferId,
        next_chunk_index: u32,
        credit_chunks: u32,
    ) -> Result<(), String> {
        if attachment.transfer_id != transfer_id
            || attachment.finish_sent
            || next_chunk_index < attachment.acknowledged_chunks
            || next_chunk_index > attachment.sent_chunks
            || credit_chunks > ATTACHMENT_CREDIT_MAX_CHUNKS
        {
            return Err("Host sent an invalid attachment acknowledgement".to_owned());
        }
        let credit_end = next_chunk_index
            .checked_add(credit_chunks)
            .ok_or_else(|| "Host sent an invalid attachment window".to_owned())?;
        if credit_end > attachment.total_chunks || credit_end < attachment.sent_chunks {
            return Err("Host sent an invalid attachment window".to_owned());
        }
        attachment.acknowledged_chunks = next_chunk_index;

        while attachment.sent_chunks < credit_end {
            let chunk_index = attachment.sent_chunks;
            let start = usize::try_from(chunk_index)
                .ok()
                .and_then(|index| index.checked_mul(BULK_CHUNK_MAX_BYTES))
                .ok_or_else(|| "attachment chunk offset overflowed".to_owned())?;
            let end = start
                .saturating_add(BULK_CHUNK_MAX_BYTES)
                .min(attachment.data.len());
            let bytes = attachment.data[start..end].to_vec();
            let plaintext_len = u32::try_from(bytes.len())
                .map_err(|_| "attachment chunk is too large".to_owned())?;
            self.queue_attachment_payload(
                RouteMetadataV1::AttachmentChunk {
                    transfer_id,
                    client_id: self
                        .client_id
                        .ok_or_else(|| "attachment upload requires a client ID".to_owned())?,
                    chunk_index,
                    plaintext_len,
                },
                &SealedPayloadV1::AttachmentChunk {
                    transfer_id,
                    chunk_index,
                    bytes,
                },
            )?;
            attachment.sent_chunks = attachment
                .sent_chunks
                .checked_add(1)
                .ok_or_else(|| "attachment chunk sequence is exhausted".to_owned())?;
        }

        if attachment.acknowledged_chunks == attachment.total_chunks
            && attachment.sent_chunks == attachment.total_chunks
        {
            let client_id = self
                .client_id
                .ok_or_else(|| "attachment upload requires a client ID".to_owned())?;
            self.queue_attachment_payload(
                RouteMetadataV1::AttachmentFinish {
                    transfer_id,
                    client_id,
                },
                &SealedPayloadV1::AttachmentFinish {
                    transfer_id,
                    total_size: attachment.total_size(),
                    total_chunks: attachment.total_chunks,
                    sha256: attachment.sha256,
                },
            )?;
            attachment.finish_sent = true;
        }
        Ok(())
    }

    fn handle_attachment_result(
        &mut self,
        transfer_id: TransferId,
        result: AttachmentResultV1,
    ) -> Result<Value, JsError> {
        let attachment = self
            .outgoing_attachment
            .take()
            .ok_or_else(|| JsError::new("Host completed an unknown attachment"))?;
        if attachment.transfer_id != transfer_id || !attachment.finish_sent {
            self.outgoing_attachment = Some(attachment);
            return Err(JsError::new("Host completed the wrong attachment"));
        }
        Ok(match result {
            AttachmentResultV1::Accepted { reference } => json!({
                "kind": "attachment_complete",
                "message": "Host accepted and staged the attachment",
                "name": attachment.display_name,
                "completedBytes": attachment.total_size(),
                "totalBytes": attachment.total_size(),
                "reference": reference
            }),
            AttachmentResultV1::Rejected { reason } => json!({
                "kind": "attachment_failed",
                "message": attachment_abort_message(reason),
                "name": attachment.display_name,
                "completedBytes": attachment.total_size(),
                "totalBytes": attachment.total_size()
            }),
        })
    }

    fn queue_attachment_payload(
        &mut self,
        metadata: RouteMetadataV1,
        payload: &SealedPayloadV1,
    ) -> Result<(), String> {
        let client_id = self
            .client_id
            .ok_or_else(|| "attachment upload requires an assigned client ID".to_owned())?;
        let route = metadata.route();
        let previous = match route {
            SealedRoute::AttachmentOffer => self.attachment_offer_seq,
            SealedRoute::AttachmentChunk => self.attachment_chunk_seq,
            SealedRoute::AttachmentFinish => self.attachment_finish_seq,
            _ => return Err("browser attachment sender used an invalid route".to_owned()),
        };
        let route_seq = previous
            .checked_add(1)
            .ok_or_else(|| "sealed attachment route sequence exhausted".to_owned())?;
        let envelope = sealed::seal(
            self.invite.room_key(),
            self.invite.session_id(),
            SenderId::Joiner(client_id),
            route_seq,
            metadata,
            payload,
        )
        .map_err(|error| format!("could not encrypt attachment data: {error}"))?;
        let encoded = sealed::encode(&envelope)
            .map_err(|error| format!("could not encode attachment data: {error}"))?;
        match route {
            SealedRoute::AttachmentOffer => self.attachment_offer_seq = route_seq,
            SealedRoute::AttachmentChunk => self.attachment_chunk_seq = route_seq,
            SealedRoute::AttachmentFinish => self.attachment_finish_seq = route_seq,
            _ => return Err("browser attachment sender used an invalid route".to_owned()),
        }
        self.outbound_binary.push_back(encoded);
        Ok(())
    }
}

fn attachment_total_chunks(size: usize) -> Result<u32, JsError> {
    u32::try_from(size.div_ceil(BULK_CHUNK_MAX_BYTES))
        .map_err(|_| JsError::new("attachment has too many chunks"))
}

fn normalize_mime(mime: &str) -> Result<Option<String>, JsError> {
    const MIME_MAX_BYTES: usize = 127;

    let mime = mime.trim();
    if mime.is_empty() {
        return Ok(None);
    }
    if mime.as_bytes().contains(&0) || mime.len() > MIME_MAX_BYTES {
        return Err(JsError::new("attachment MIME type is invalid"));
    }
    Ok(Some(mime.to_owned()))
}

fn sanitize_attachment_name(name: &str) -> String {
    const ATTACHMENT_NAME_MAX_BYTES: usize = 255;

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
    let mut sanitized = sanitized.trim_matches([' ', '.']).to_owned();
    if sanitized.is_empty() {
        "attachment".clone_into(&mut sanitized);
    }
    let stem = sanitized.split('.').next().unwrap_or_default();
    if is_windows_reserved_name(stem) {
        sanitized.insert(0, '_');
    }
    truncate_utf8(&mut sanitized, ATTACHMENT_NAME_MAX_BYTES);
    if sanitized.is_empty() {
        "attachment".to_owned()
    } else {
        sanitized
    }
}

fn is_windows_reserved_name(stem: &str) -> bool {
    let uppercase = stem.to_ascii_uppercase();
    matches!(uppercase.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || uppercase
            .strip_prefix("COM")
            .or_else(|| uppercase.strip_prefix("LPT"))
            .is_some_and(|suffix| suffix.len() == 1 && matches!(suffix.as_bytes()[0], b'1'..=b'9'))
}

fn truncate_utf8(value: &mut String, max_bytes: usize) {
    if value.len() <= max_bytes {
        return;
    }
    let mut boundary = max_bytes;
    while !value.is_char_boundary(boundary) {
        boundary -= 1;
    }
    value.truncate(boundary);
}

const fn is_attachment_protocol_error(code: ProtocolErrorCode) -> bool {
    matches!(
        code,
        ProtocolErrorCode::AttachmentInFlight
            | ProtocolErrorCode::AttachmentTooLarge
            | ProtocolErrorCode::AttachmentProtocolError
            | ProtocolErrorCode::AttachmentWindowExceeded
    )
}

const fn attachment_protocol_error_message(code: ProtocolErrorCode) -> &'static str {
    match code {
        ProtocolErrorCode::AttachmentInFlight => "Another attachment is already in flight",
        ProtocolErrorCode::AttachmentTooLarge => "Attachment exceeds the broker limit",
        ProtocolErrorCode::AttachmentProtocolError => "Attachment protocol validation failed",
        ProtocolErrorCode::AttachmentWindowExceeded => "Attachment exceeded its credit window",
        _ => "Attachment upload failed",
    }
}

const fn attachment_abort_message(reason: AttachmentAbortReason) -> &'static str {
    match reason {
        AttachmentAbortReason::Rejected => "Host rejected the attachment",
        AttachmentAbortReason::TooLarge => "Attachment exceeds the size limit",
        AttachmentAbortReason::InvalidMetadata => "Attachment metadata is invalid",
        AttachmentAbortReason::InvalidChunk => "Attachment data is invalid",
        AttachmentAbortReason::WindowExceeded => "Attachment exceeded its credit window",
        AttachmentAbortReason::IntegrityMismatch => "Attachment integrity check failed",
        AttachmentAbortReason::Timeout => "Attachment upload timed out",
        AttachmentAbortReason::HostUnavailable => "Host is unavailable",
        AttachmentAbortReason::StagingFailed => "Host could not stage the attachment",
        AttachmentAbortReason::IngestFailed => "Host could not ingest the attachment",
        AttachmentAbortReason::UnsupportedTarget => {
            "This terminal target does not support attachments"
        }
        AttachmentAbortReason::NotFound => "Attachment source was not found",
        AttachmentAbortReason::NotRegularFile => "Attachment source is not a regular file",
        AttachmentAbortReason::UnsafeType => "Attachment type is not safe to open",
        AttachmentAbortReason::ReadFailed => "Attachment could not be read",
        AttachmentAbortReason::ReceiverUnavailable => "Attachment receiver is unavailable",
        AttachmentAbortReason::OpenFailed => "Attachment could not be opened",
    }
}

/// Run the native-producer/WASM-consumer compatibility gate in a real page.
#[wasm_bindgen(js_name = compatibilityReport)]
pub fn compatibility_report() -> Result<String, JsError> {
    let report = verify_compatibility().map_err(js_error)?;
    action_json(&json!({
        "snapshotCases": report.snapshot_cases,
        "openedNativeFrame": report.opened_native_frame,
        "sealedOutboundFrame": report.sealed_outbound_frame
    }))
}

fn next_sequence(value: &mut u64) -> Result<u64, JsError> {
    *value = value
        .checked_add(1)
        .ok_or_else(|| JsError::new("sealed route sequence exhausted"))?;
    Ok(*value)
}

fn action_json(value: &Value) -> Result<String, JsError> {
    serde_json::to_string(&value).map_err(js_error)
}

fn js_error(error: impl std::fmt::Display) -> JsError {
    JsError::new(&error.to_string())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::panic, clippy::too_many_lines, clippy::unwrap_used)]

    use muxdock_core::vt::{ScreenBuffer, ScreenSize, VtParser};
    use muxdock_share_proto::{
        BULK_CHUNK_MAX_BYTES, SHARE_PROTOCOL_VERSION,
        control::{ClientPresence, ControlFrameV1, JoinerPhase, encode as encode_control},
        error::{ProtocolErrorCode, RoomCloseReason},
        ids::{ClientId, JoinToken, RoomKey, SessionId, SnapshotId},
        payload::{
            AttachmentKindV1, AttachmentResultV1, RouteMetadataV1, SealedPayloadV1, SenderId,
            SessionGitInfoV1, SessionMetadataV1, SessionSubscriptionUsageV1, SessionTargetKindV1,
            SessionUsageV1, TerminalSeq,
        },
        sealed::{self, Recipient, SequenceTracker},
        snapshot_codec::encode_snapshot,
    };
    use serde_json::Value;
    use sha2::{Digest, Sha256};
    use wasm_bindgen_test::wasm_bindgen_test;

    use super::{
        BrowserTerminalViewport, WEB_TERMINAL_DEFAULT_COLOR, WEB_TERMINAL_RGB_TAG, WebJoiner,
        scrollback_row_text, terminal_view_cell_rows, terminal_view_lines,
    };

    fn terminal_with_history() -> VtParser<ScreenBuffer> {
        let mut terminal = VtParser::new(ScreenBuffer::new(ScreenSize { cols: 12, rows: 3 }));
        for index in 0..8 {
            terminal.feed(format!("row-{index:02}\r\n").as_bytes());
        }
        terminal
    }

    #[wasm_bindgen_test]
    fn browser_terminal_viewport_reaches_oldest_history_and_returns_live() {
        let terminal = terminal_with_history();
        let screen = terminal.sink();
        let scrollback_rows = u32::try_from(screen.scrollback_rows()).unwrap();
        assert!(scrollback_rows >= 5);

        let mut viewport = BrowserTerminalViewport::default();
        viewport.reset(screen);
        assert_eq!(
            terminal_view_lines(screen, viewport.scroll_back()),
            screen.visible_rows()
        );

        let oldest = scrollback_row_text(screen, 0);
        assert!(viewport.scroll_by(screen, i32::MAX));
        assert_eq!(viewport.scroll_back(), scrollback_rows);
        assert_eq!(
            terminal_view_lines(screen, viewport.scroll_back())[0],
            oldest,
            "maximum scrollback must reveal the oldest retained row"
        );

        assert!(viewport.scroll_to_live(screen));
        assert_eq!(viewport.scroll_back(), 0);
        assert_eq!(terminal_view_lines(screen, 0), screen.visible_rows());
    }

    #[wasm_bindgen_test]
    fn browser_terminal_viewport_pins_output_and_resets_on_screen_change() {
        let mut terminal = terminal_with_history();
        let mut viewport = BrowserTerminalViewport::default();
        viewport.reset(terminal.sink());
        assert!(viewport.scroll_by(terminal.sink(), 2));
        let before = terminal_view_lines(terminal.sink(), viewport.scroll_back());

        terminal.feed(b"next-row\r\n");
        viewport.pin_after_output(terminal.sink());
        assert_eq!(
            terminal_view_lines(terminal.sink(), viewport.scroll_back()),
            before,
            "new output must not move a scrolled browser viewport"
        );

        terminal.feed(b"\x1b[?1049h");
        viewport.pin_after_output(terminal.sink());
        assert_eq!(
            viewport.scroll_back(),
            0,
            "changing the authoritative scrollback ring returns to live"
        );
    }

    #[wasm_bindgen_test]
    fn browser_terminal_cells_preserve_cjk_columns_and_ansi_attributes() {
        let mut terminal = VtParser::new(ScreenBuffer::new(ScreenSize { cols: 12, rows: 2 }));
        terminal.feed("\x1b[31m红\x1b[0m|\x1b[1;3;4;9;38;2;10;20;30;48;5;25mX".as_bytes());

        let rows = terminal_view_cell_rows(terminal.sink(), 0);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].len(), 3, "trailing default cells stay compact");
        assert_eq!(rows[0][0], (0, 2, '红', 0, 1, WEB_TERMINAL_DEFAULT_COLOR));
        assert_eq!(
            rows[0][1],
            (
                2,
                1,
                '|',
                0,
                WEB_TERMINAL_DEFAULT_COLOR,
                WEB_TERMINAL_DEFAULT_COLOR,
            )
        );
        assert_eq!(
            rows[0][2],
            (3, 1, 'X', 43, WEB_TERMINAL_RGB_TAG | 0x0a_14_1e, 25,)
        );
    }

    #[wasm_bindgen_test]
    fn browser_joiner_exposes_and_refreshes_encrypted_agent_metadata() {
        let sid = SessionId::from_bytes([0x21; 16]);
        let token = JoinToken::from_bytes([0x22; 32]);
        let room_key = RoomKey::from_bytes([0x23; 32]);
        let client_id = ClientId::from_bytes([0x24; 16]);
        let invite = format!(
            "muxdock://join?broker=ws%3A%2F%2F127.0.0.1%3A8787%2Fws&sid={}&token={}#v={SHARE_PROTOCOL_VERSION}&rk={}",
            sid.to_base64url(),
            token.to_base64url().as_str(),
            room_key.to_base64url().as_str(),
        );
        let mut joiner = WebJoiner::new(&invite).unwrap();
        joiner
            .handle_control(
                &encode_control(&ControlFrameV1::JoinOk {
                    sid,
                    client_id,
                    attachment_credit_chunks: 8,
                })
                .unwrap(),
            )
            .unwrap();

        let metadata = SessionMetadataV1 {
            project_path: "/srv/muxdock".to_owned(),
            host_label: "dev@buildbox".to_owned(),
            target_kind: SessionTargetKindV1::Ssh,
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
                five_hour_resets_at: Some(1_800_000_000),
                week_resets_at: Some(1_800_500_000),
            }),
        };
        let session = host_frame(
            &room_key,
            sid,
            1,
            RouteMetadataV1::SessionInfo,
            &SealedPayloadV1::SessionInfo {
                title: "Shared agent".to_owned(),
                tool: "Claude Code".to_owned(),
                metadata: Box::new(metadata.clone()),
            },
        );
        let action: Value = serde_json::from_str(&joiner.handle_binary(&session).unwrap()).unwrap();
        assert_eq!(action["kind"], "session");

        let rendered: Value = serde_json::from_str(&joiner.render_state().unwrap()).unwrap();
        assert_eq!(rendered["cols"], 0);
        assert_eq!(rendered["title"], "Shared agent");
        assert_eq!(rendered["tool"], "Claude Code");
        assert_eq!(rendered["metadata"]["project_path"], "/srv/muxdock");
        assert_eq!(rendered["metadata"]["host_label"], "dev@buildbox");
        assert_eq!(rendered["metadata"]["target_kind"], "ssh");
        assert_eq!(
            rendered["metadata"]["model"],
            metadata.model.as_deref().unwrap()
        );
        assert_eq!(rendered["metadata"]["effort"], "high");
        assert_eq!(rendered["metadata"]["usage"]["used_tokens"], 42_000);
        assert_eq!(rendered["metadata"]["subscription"]["five_hour_pct"], 23.5);

        let mut updated = metadata;
        updated.model = Some("claude-sonnet-4-6".to_owned());
        updated.usage.as_mut().unwrap().used_tokens = 64_000;
        updated.subscription.as_mut().unwrap().week_pct = Some(62.0);
        let update = host_frame(
            &room_key,
            sid,
            2,
            RouteMetadataV1::SessionInfo,
            &SealedPayloadV1::SessionInfo {
                title: "Shared agent".to_owned(),
                tool: "Claude Code".to_owned(),
                metadata: Box::new(updated),
            },
        );
        joiner.handle_binary(&update).unwrap();
        let rendered: Value = serde_json::from_str(&joiner.render_state().unwrap()).unwrap();
        assert_eq!(rendered["metadata"]["model"], "claude-sonnet-4-6");
        assert_eq!(rendered["metadata"]["usage"]["used_tokens"], 64_000);
        assert_eq!(rendered["metadata"]["subscription"]["week_pct"], 62.0);
    }

    #[wasm_bindgen_test]
    fn browser_joiner_restores_acks_and_interacts_with_native_frames() {
        let sid = SessionId::from_bytes([0x31; 16]);
        let token = JoinToken::from_bytes([0x32; 32]);
        let room_key = RoomKey::from_bytes([0x33; 32]);
        let client_id = ClientId::from_bytes([0x34; 16]);
        let snapshot_id = SnapshotId::from_bytes([0x35; 16]);
        let token_encoded = token.to_base64url();
        let room_key_encoded = room_key.to_base64url();
        let invite = format!(
            "muxdock://join?broker=ws%3A%2F%2F127.0.0.1%3A8787%2Fws&sid={}&token={}#v={SHARE_PROTOCOL_VERSION}&rk={}",
            sid.to_base64url(),
            token_encoded.as_str(),
            room_key_encoded.as_str(),
        );
        let mut joiner = WebJoiner::new(&invite).unwrap();

        assert!(matches!(
            muxdock_share_proto::control::decode(joiner.join_control().unwrap().as_bytes()).unwrap(),
            ControlFrameV1::Join { sid: joined_sid, .. } if joined_sid == sid
        ));
        assert!(matches!(
            muxdock_share_proto::control::decode(joiner.heartbeat_control().unwrap().as_bytes())
                .unwrap(),
            ControlFrameV1::Ping
        ));
        let join_ok = encode_control(&ControlFrameV1::JoinOk {
            sid,
            client_id,
            attachment_credit_chunks: 8,
        })
        .unwrap();
        joiner.handle_control(&join_ok).unwrap();

        let mut host = VtParser::new(ScreenBuffer::new(ScreenSize { cols: 20, rows: 3 }));
        host.feed(b"native snapshot\x1b[?9001h");
        let base_terminal_seq = TerminalSeq::new(1);
        let encoded =
            encode_snapshot(&host.export_terminal_bootstrap(base_terminal_seq).unwrap()).unwrap();
        let descriptor = encoded.descriptor();
        let total_chunks = descriptor.total_chunks().unwrap();

        let begin = host_frame(
            &room_key,
            sid,
            1,
            RouteMetadataV1::TerminalSnapshotBegin {
                snapshot_id,
                target_client_id: client_id,
                base_terminal_seq,
                format_version: descriptor.format_version,
                compressed_size: descriptor.compressed_size,
            },
            &SealedPayloadV1::TerminalSnapshotBegin {
                snapshot_id,
                base_terminal_seq,
                format_version: descriptor.format_version,
                compressed_size: descriptor.compressed_size,
                decoded_size: descriptor.decoded_size,
                sha256: descriptor.sha256,
            },
        );
        joiner.handle_binary(&begin).unwrap();

        for chunk in encoded.chunks() {
            let frame = host_frame(
                &room_key,
                sid,
                u64::from(chunk.index) + 1,
                RouteMetadataV1::TerminalSnapshotChunk {
                    snapshot_id,
                    target_client_id: client_id,
                    chunk_index: chunk.index,
                    plaintext_len: u32::try_from(chunk.bytes.len()).unwrap(),
                },
                &SealedPayloadV1::TerminalSnapshotChunk {
                    snapshot_id,
                    chunk_index: chunk.index,
                    bytes: chunk.bytes.to_vec(),
                },
            );
            joiner.handle_binary(&frame).unwrap();
        }
        let finish = host_frame(
            &room_key,
            sid,
            1,
            RouteMetadataV1::TerminalSnapshotFinish {
                snapshot_id,
                target_client_id: client_id,
                total_chunks,
            },
            &SealedPayloadV1::TerminalSnapshotFinish {
                snapshot_id,
                total_chunks,
            },
        );
        joiner.handle_binary(&finish).unwrap();

        let ack = joiner.take_outbound();
        let envelope = sealed::decode(&ack).unwrap();
        let mut host_tracker = SequenceTracker::default();
        assert!(matches!(
            sealed::open(
                &room_key,
                sid,
                Recipient::Host,
                &mut host_tracker,
                &envelope,
            )
            .unwrap(),
            SealedPayloadV1::TerminalSnapshotAck {
                snapshot_id: ack_id,
                base_terminal_seq: ack_base,
            } if ack_id == snapshot_id && ack_base == base_terminal_seq
        ));

        assert!(
            joiner.send_escape(0).is_err(),
            "Escape stays gated before Active"
        );
        assert!(
            joiner.send_paste("clipboard").is_err(),
            "paste stays gated before Active"
        );
        assert!(joiner.send_named_key("enter", 0).is_err());
        let active = encode_control(&ControlFrameV1::PresenceChanged {
            sid,
            clients: vec![ClientPresence {
                client_id,
                phase: JoinerPhase::Active,
            }],
        })
        .unwrap();
        joiner.handle_control(&active).unwrap();
        joiner.tool = "Codex".into();
        assert_eq!(
            joiner.normalize_paste_text("“中国”\t00\r\n"),
            "“中国”    00\n"
        );
        let input = joiner.send_input("中文双引号：“中国”").unwrap();
        let envelope = sealed::decode(&input).unwrap();
        assert!(matches!(
            sealed::open(
                &room_key,
                sid,
                Recipient::Host,
                &mut host_tracker,
                &envelope,
            )
            .unwrap(),
            SealedPayloadV1::ViewerInput { bytes }
                if bytes == muxdock_core::vt::paste::text_bytes("中文双引号：“中国”", true)
        ));

        let frame = joiner.send_paste("第一行\r\n00😀").unwrap();
        let envelope = sealed::decode(&frame).unwrap();
        assert!(matches!(
            sealed::open(&room_key, sid, Recipient::Host, &mut host_tracker, &envelope).unwrap(),
            SealedPayloadV1::ViewerInput { bytes }
                if bytes == muxdock_core::vt::paste::encode("第一行\r\n00😀", false, true, false)
        ));

        for (control_state, expected) in [
            (0, b"\x1b[27;1;27;1;0;1_\x1b[27;1;27;0;0;1_".as_slice()),
            (26, b"\x1b[27;1;27;1;26;1_\x1b[27;1;27;0;26;1_".as_slice()),
        ] {
            let frame = joiner.send_escape(control_state).unwrap();
            let envelope = sealed::decode(&frame).unwrap();
            assert!(matches!(
                sealed::open(&room_key, sid, Recipient::Host, &mut host_tracker, &envelope).unwrap(),
                SealedPayloadV1::ViewerInput { bytes } if bytes == expected
            ));
        }

        for (name, expected) in [
            (
                "arrow-down",
                b"\x1b[40;80;0;1;0;1_\x1b[40;80;0;0;0;1_".as_slice(),
            ),
            (
                "enter",
                b"\x1b[13;28;13;1;0;1_\x1b[13;28;13;0;0;1_".as_slice(),
            ),
            (
                "ctrl-/",
                b"\x1b[191;53;47;1;8;1_\x1b[191;53;47;0;8;1_".as_slice(),
            ),
        ] {
            let frame = joiner.send_named_key(name, 0).unwrap();
            let envelope = sealed::decode(&frame).unwrap();
            assert!(matches!(
                sealed::open(&room_key, sid, Recipient::Host, &mut host_tracker, &envelope).unwrap(),
                SealedPayloadV1::ViewerInput { bytes } if bytes == expected
            ));
        }
        let output_bytes = b"\x1b[?9001l\x1b[?2004h\x1b[?1h + native output";
        let output_seq = TerminalSeq::new(2);
        let encoded = muxdock_share_proto::output_codec::OutputEncoderV1::new()
            .encode(output_bytes, false)
            .unwrap();
        let output = host_frame(
            &room_key,
            sid,
            1,
            RouteMetadataV1::HostOutput {
                terminal_seq: output_seq,
                plaintext_len: u32::try_from(encoded.bytes.len()).unwrap(),
            },
            &SealedPayloadV1::HostOutput {
                terminal_seq: output_seq,
                reset: encoded.reset,
                decoded_len: encoded.decoded_len,
                bytes: encoded.bytes,
            },
        );
        joiner.handle_binary(&output).unwrap();
        let frame = joiner.send_named_key("ctrl-/", 8).unwrap();
        let envelope = sealed::decode(&frame).unwrap();
        assert!(matches!(
            sealed::open(&room_key, sid, Recipient::Host, &mut host_tracker, &envelope).unwrap(),
            SealedPayloadV1::ViewerInput { bytes } if bytes == b"\x1f"
        ));
        let frame = joiner.send_named_key("arrow-down", 0).unwrap();
        let envelope = sealed::decode(&frame).unwrap();
        assert!(matches!(
            sealed::open(&room_key, sid, Recipient::Host, &mut host_tracker, &envelope).unwrap(),
            SealedPayloadV1::ViewerInput { bytes } if bytes == b"\x1bOB"
        ));
        let rendered: Value = serde_json::from_str(&joiner.render_state().unwrap()).unwrap();
        let lines = rendered["lines"].as_array().unwrap();
        let rendered_text = lines.iter().filter_map(Value::as_str).collect::<String>();
        assert!(rendered_text.contains("native snapshot + native output"));
        let frame = joiner.send_escape(0).unwrap();
        let envelope = sealed::decode(&frame).unwrap();
        assert!(
            matches!(
                sealed::open(&room_key, sid, Recipient::Host, &mut host_tracker, &envelope).unwrap(),
                SealedPayloadV1::ViewerInput { bytes } if bytes == b"\x1b"
            ),
            "continued host output must restore legacy Escape when mode 9001 is disabled"
        );
        let frame = joiner.send_paste("line 1\r\nline 2").unwrap();
        let envelope = sealed::decode(&frame).unwrap();
        assert!(matches!(
            sealed::open(&room_key, sid, Recipient::Host, &mut host_tracker, &envelope).unwrap(),
            SealedPayloadV1::ViewerInput { bytes } if bytes == b"\x1b[200~line 1\nline 2\x1b[201~"
        ));
    }

    #[wasm_bindgen_test]
    fn browser_attachment_obeys_credit_verifies_digest_and_keeps_input_active() {
        let sid = SessionId::from_bytes([0x41; 16]);
        let token = JoinToken::from_bytes([0x42; 32]);
        let room_key = RoomKey::from_bytes([0x43; 32]);
        let client_id = ClientId::from_bytes([0x44; 16]);
        let invite = format!(
            "muxdock://join?broker=ws%3A%2F%2F127.0.0.1%3A8787%2Fws&sid={}&token={}#v={SHARE_PROTOCOL_VERSION}&rk={}",
            sid.to_base64url(),
            token.to_base64url().as_str(),
            room_key.to_base64url().as_str(),
        );
        let mut joiner = WebJoiner::new(&invite).unwrap();
        joiner
            .handle_control(
                &encode_control(&ControlFrameV1::JoinOk {
                    sid,
                    client_id,
                    attachment_credit_chunks: 2,
                })
                .unwrap(),
            )
            .unwrap();
        joiner
            .handle_control(
                &encode_control(&ControlFrameV1::PresenceChanged {
                    sid,
                    clients: vec![ClientPresence {
                        client_id,
                        phase: JoinerPhase::Active,
                    }],
                })
                .unwrap(),
            )
            .unwrap();

        let data: Vec<u8> = (0..(BULK_CHUNK_MAX_BYTES * 2 + 17))
            .map(|index| u8::try_from(index % 251).unwrap())
            .collect();
        let action: Value = serde_json::from_str(
            &joiner
                .start_attachment("photos/phone-shot.png", "image/png", true, &data)
                .unwrap(),
        )
        .unwrap();
        assert_eq!(action["kind"], "attachment_started");

        let mut host_tracker = SequenceTracker::default();
        let offer = open_joiner_frame(&room_key, sid, &mut host_tracker, &joiner.take_outbound());
        let transfer_id = match offer {
            SealedPayloadV1::AttachmentOffer {
                transfer_id,
                kind,
                declared_size,
                display_name,
                mime,
            } => {
                assert_eq!(kind, AttachmentKindV1::Image);
                assert_eq!(declared_size, u64::try_from(data.len()).unwrap());
                assert_eq!(display_name, "phone-shot.png");
                assert_eq!(mime.as_deref(), Some("image/png"));
                transfer_id
            }
            payload => panic!("unexpected payload: {payload:?}"),
        };

        let first_ack = host_frame(
            &room_key,
            sid,
            1,
            RouteMetadataV1::AttachmentAck {
                transfer_id,
                client_id,
                next_chunk_index: 0,
                credit_chunks: 2,
            },
            &SealedPayloadV1::AttachmentAck {
                transfer_id,
                next_chunk_index: 0,
                credit_chunks: 2,
            },
        );
        let progress: Value =
            serde_json::from_str(&joiner.handle_binary(&first_ack).unwrap()).unwrap();
        assert_eq!(progress["kind"], "attachment_progress");
        assert_eq!(progress["phase"], "sending");

        let mut received = Vec::new();
        for expected_index in 0..2 {
            match open_joiner_frame(&room_key, sid, &mut host_tracker, &joiner.take_outbound()) {
                SealedPayloadV1::AttachmentChunk {
                    transfer_id: chunk_transfer_id,
                    chunk_index,
                    bytes,
                } => {
                    assert_eq!(chunk_transfer_id, transfer_id);
                    assert_eq!(chunk_index, expected_index);
                    received.extend(bytes);
                }
                payload => panic!("unexpected payload: {payload:?}"),
            }
        }
        assert!(joiner.take_outbound().is_empty());

        let final_chunk_ack = host_frame(
            &room_key,
            sid,
            2,
            RouteMetadataV1::AttachmentAck {
                transfer_id,
                client_id,
                next_chunk_index: 2,
                credit_chunks: 1,
            },
            &SealedPayloadV1::AttachmentAck {
                transfer_id,
                next_chunk_index: 2,
                credit_chunks: 1,
            },
        );
        joiner.handle_binary(&final_chunk_ack).unwrap();
        match open_joiner_frame(&room_key, sid, &mut host_tracker, &joiner.take_outbound()) {
            SealedPayloadV1::AttachmentChunk {
                chunk_index, bytes, ..
            } => {
                assert_eq!(chunk_index, 2);
                received.extend(bytes);
            }
            payload => panic!("unexpected payload: {payload:?}"),
        }
        assert_eq!(received, data);

        let finish_ack = host_frame(
            &room_key,
            sid,
            3,
            RouteMetadataV1::AttachmentAck {
                transfer_id,
                client_id,
                next_chunk_index: 3,
                credit_chunks: 0,
            },
            &SealedPayloadV1::AttachmentAck {
                transfer_id,
                next_chunk_index: 3,
                credit_chunks: 0,
            },
        );
        let processing: Value =
            serde_json::from_str(&joiner.handle_binary(&finish_ack).unwrap()).unwrap();
        assert_eq!(processing["phase"], "processing");
        match open_joiner_frame(&room_key, sid, &mut host_tracker, &joiner.take_outbound()) {
            SealedPayloadV1::AttachmentFinish {
                transfer_id: finished_id,
                total_size,
                total_chunks,
                sha256,
            } => {
                assert_eq!(finished_id, transfer_id);
                assert_eq!(total_size, u64::try_from(data.len()).unwrap());
                assert_eq!(total_chunks, 3);
                assert_eq!(sha256, <[u8; 32]>::from(Sha256::digest(&data)));
            }
            payload => panic!("unexpected payload: {payload:?}"),
        }

        let result = host_frame(
            &room_key,
            sid,
            1,
            RouteMetadataV1::AttachmentResult {
                transfer_id,
                client_id,
            },
            &SealedPayloadV1::AttachmentResult {
                transfer_id,
                result: AttachmentResultV1::Accepted {
                    reference: "@.muxdock/upload/phone-shot.png".to_owned(),
                },
            },
        );
        let completed: Value =
            serde_json::from_str(&joiner.handle_binary(&result).unwrap()).unwrap();
        assert_eq!(completed["kind"], "attachment_complete");
        assert_eq!(completed["name"], "phone-shot.png");
        assert!(joiner.outgoing_attachment.is_none());

        let input = joiner.send_input("still interactive").unwrap();
        assert!(matches!(
            open_joiner_frame(&room_key, sid, &mut host_tracker, &input),
            SealedPayloadV1::ViewerInput { bytes } if bytes == b"still interactive"
        ));
    }

    #[wasm_bindgen_test]
    fn attachment_name_sanitization_keeps_only_a_bounded_basename() {
        assert_eq!(
            super::sanitize_attachment_name(r"C:\\temp\\CON.txt"),
            "_CON.txt"
        );
        assert_eq!(
            super::sanitize_attachment_name("../photo?.png"),
            "photo_.png"
        );
        let long = format!("{}.png", "图".repeat(100));
        let sanitized = super::sanitize_attachment_name(&long);
        assert!(sanitized.len() <= 255);
        assert!(sanitized.is_char_boundary(sanitized.len()));
    }

    #[wasm_bindgen_test]
    fn host_outage_is_retryable_but_room_expiry_is_terminal() {
        let sid = SessionId::from_bytes([0x71; 16]);
        let token = JoinToken::from_bytes([0x72; 32]);
        let room_key = RoomKey::from_bytes([0x73; 32]);
        let invite = format!(
            "muxdock://join?broker=ws%3A%2F%2F127.0.0.1%3A8787%2Fws&sid={}&token={}#v={SHARE_PROTOCOL_VERSION}&rk={}",
            sid.to_base64url(),
            token.to_base64url().as_str(),
            room_key.to_base64url().as_str(),
        );
        let mut joiner = WebJoiner::new(&invite).unwrap();

        let disconnected: Value = serde_json::from_str(
            &joiner
                .handle_control(
                    &encode_control(&ControlFrameV1::Closed {
                        sid,
                        reason: RoomCloseReason::HostDisconnected,
                    })
                    .unwrap(),
                )
                .unwrap(),
        )
        .unwrap();
        assert_eq!(disconnected["retryable"], true);

        let expired: Value = serde_json::from_str(
            &joiner
                .handle_control(
                    &encode_control(&ControlFrameV1::Closed {
                        sid,
                        reason: RoomCloseReason::HostReconnectTimeout,
                    })
                    .unwrap(),
                )
                .unwrap(),
        )
        .unwrap();
        assert_eq!(expired["retryable"], false);

        let unavailable: Value = serde_json::from_str(
            &joiner
                .handle_control(
                    &encode_control(&ControlFrameV1::Error {
                        code: ProtocolErrorCode::HostUnavailable,
                    })
                    .unwrap(),
                )
                .unwrap(),
        )
        .unwrap();
        assert_eq!(unavailable["retryable"], true);

        let unknown_room: Value = serde_json::from_str(
            &joiner
                .handle_control(
                    &encode_control(&ControlFrameV1::Error {
                        code: ProtocolErrorCode::UnknownRoom,
                    })
                    .unwrap(),
                )
                .unwrap(),
        )
        .unwrap();
        assert_eq!(unknown_room["retryable"], false);
    }

    fn host_frame(
        room_key: &RoomKey,
        sid: SessionId,
        route_seq: u64,
        metadata: RouteMetadataV1,
        payload: &SealedPayloadV1,
    ) -> Vec<u8> {
        let envelope =
            sealed::seal(room_key, sid, SenderId::Host, route_seq, metadata, payload).unwrap();
        sealed::encode(&envelope).unwrap()
    }

    fn open_joiner_frame(
        room_key: &RoomKey,
        sid: SessionId,
        tracker: &mut SequenceTracker,
        frame: &[u8],
    ) -> SealedPayloadV1 {
        let envelope = sealed::decode(frame).unwrap();
        sealed::open(room_key, sid, Recipient::Host, tracker, &envelope).unwrap()
    }
}
