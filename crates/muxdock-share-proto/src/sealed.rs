use crate::{
    SEALED_FRAME_MAX_BYTES, SHARE_PROTOCOL_VERSION,
    crypto::{self, CryptoError, NONCE_BYTES, Nonce},
    error::ProtocolVersionError,
    ids::{ClientId, RoomKey, SessionId},
    payload::{self, RouteMetadataV1, SealedPayloadV1, SealedRoute, SenderId, ValidationError},
};
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, error::Error as StdError, fmt};
use zeroize::Zeroizing;

const MAGIC: [u8; 4] = *b"MXSH";
const PREFIX_BYTES: usize = MAGIC.len() + size_of::<u16>();
const TAG_BYTES: usize = 16;
const AAD_DOMAIN: &[u8] = b"muxdock-share-sealed";

/// Broker-visible, end-to-end encrypted binary envelope.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SealedEnvelopeV1 {
    pub sid: SessionId,
    pub sender: SenderId,
    pub route: SealedRoute,
    pub route_seq: u64,
    pub metadata: RouteMetadataV1,
    pub nonce: Nonce,
    pub ciphertext: Vec<u8>,
}

impl fmt::Debug for SealedEnvelopeV1 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SealedEnvelopeV1")
            .field("sid", &self.sid)
            .field("sender", &self.sender)
            .field("route", &self.route)
            .field("route_seq", &self.route_seq)
            .field("metadata", &self.metadata)
            .field("nonce", &"<redacted>")
            .field("ciphertext_len", &self.ciphertext.len())
            .finish()
    }
}

/// Local endpoint that is about to receive an envelope.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Recipient {
    Host,
    Joiner(ClientId),
}

/// Highest authenticated sequence accepted for every sender and route.
#[derive(Debug, Default)]
pub struct SequenceTracker {
    highest: HashMap<(SenderId, SealedRoute), u64>,
}

impl SequenceTracker {
    #[must_use]
    pub fn highest(&self, sender: SenderId, route: SealedRoute) -> Option<u64> {
        self.highest.get(&(sender, route)).copied()
    }

    /// Validate and accept one outer envelope for a broker-bound connection.
    ///
    /// This is the broker-side path. It atomically enforces the connection's
    /// room and assigned sender identity before advancing replay state.
    ///
    /// # Errors
    ///
    /// Returns [`EnvelopeError`] for invalid outer metadata, a mismatched room
    /// or sender binding, or a duplicate/stale route sequence.
    pub fn accept_bound(
        &mut self,
        bound_sid: SessionId,
        bound_sender: SenderId,
        envelope: &SealedEnvelopeV1,
    ) -> Result<(), EnvelopeError> {
        validate_structure(envelope)?;
        if envelope.sid != bound_sid {
            return Err(EnvelopeError::WrongRoom);
        }
        if envelope.sender != bound_sender {
            return Err(EnvelopeError::WrongSender);
        }
        self.check_fresh(envelope.sender, envelope.route, envelope.route_seq)?;
        self.commit(envelope.sender, envelope.route, envelope.route_seq);
        Ok(())
    }

    fn check_fresh(
        &self,
        sender: SenderId,
        route: SealedRoute,
        route_seq: u64,
    ) -> Result<(), EnvelopeError> {
        if route_seq == 0
            || self
                .highest(sender, route)
                .is_some_and(|highest| route_seq <= highest)
        {
            return Err(EnvelopeError::InvalidSequence);
        }
        Ok(())
    }

    fn commit(&mut self, sender: SenderId, route: SealedRoute, route_seq: u64) {
        self.highest.insert((sender, route), route_seq);
    }
}

/// Sealed-frame validation, codec, or authentication failure.
#[derive(Debug)]
pub enum EnvelopeError {
    FrameTooLarge,
    InvalidPrefix,
    Version(ProtocolVersionError),
    InvalidPostcard(postcard::Error),
    TrailingData,
    InvalidSequence,
    InvalidSenderRoute,
    WrongRoom,
    WrongSender,
    WrongRecipient,
    InvalidEnvelope,
    InvalidPayload(payload::CodecError),
    PayloadMetadata(ValidationError),
    Crypto(CryptoError),
}

impl fmt::Display for EnvelopeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::FrameTooLarge => f.write_str("sealed frame exceeds the protocol limit"),
            Self::InvalidPrefix => f.write_str("sealed frame has an invalid prefix"),
            Self::Version(error) => write!(f, "{error}"),
            Self::InvalidPostcard(_) => f.write_str("sealed envelope is not valid postcard"),
            Self::TrailingData => f.write_str("sealed envelope contains trailing data"),
            Self::InvalidSequence => f.write_str("sealed route sequence is stale or invalid"),
            Self::InvalidSenderRoute => {
                f.write_str("sealed route is not valid for the authenticated sender role")
            }
            Self::WrongRoom => f.write_str("sealed envelope belongs to a different room"),
            Self::WrongSender => {
                f.write_str("sealed envelope sender does not match the bound connection")
            }
            Self::WrongRecipient => {
                f.write_str("sealed envelope is not deliverable to this endpoint")
            }
            Self::InvalidEnvelope => f.write_str("sealed envelope metadata is invalid"),
            Self::InvalidPayload(error) => write!(f, "{error}"),
            Self::PayloadMetadata(error) => write!(f, "{error}"),
            Self::Crypto(error) => write!(f, "{error}"),
        }
    }
}

impl StdError for EnvelopeError {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        match self {
            Self::Version(error) => Some(error),
            Self::InvalidPostcard(error) => Some(error),
            Self::InvalidPayload(error) => Some(error),
            Self::PayloadMetadata(error) => Some(error),
            Self::Crypto(error) => Some(error),
            Self::FrameTooLarge
            | Self::InvalidPrefix
            | Self::TrailingData
            | Self::InvalidSequence
            | Self::InvalidSenderRoute
            | Self::WrongRoom
            | Self::WrongSender
            | Self::WrongRecipient
            | Self::InvalidEnvelope => None,
        }
    }
}

impl From<CryptoError> for EnvelopeError {
    fn from(value: CryptoError) -> Self {
        Self::Crypto(value)
    }
}

/// Validate, encode, and encrypt one V1 payload with a fresh nonce.
///
/// # Errors
///
/// Returns [`EnvelopeError`] for invalid sender/route/metadata/payload data,
/// codec failure, random-source failure, or encryption failure.
pub fn seal(
    room_key: &RoomKey,
    sid: SessionId,
    sender: SenderId,
    route_seq: u64,
    metadata: RouteMetadataV1,
    payload: &SealedPayloadV1,
) -> Result<SealedEnvelopeV1, EnvelopeError> {
    seal_impl(room_key, sid, sender, route_seq, metadata, payload, None)
}

/// Authenticate, validate, and decode one envelope for a local endpoint.
///
/// The replay tracker advances only after successful AEAD authentication and
/// complete payload validation.
///
/// # Errors
///
/// Returns [`EnvelopeError`] for a wrong room or recipient, stale sequence,
/// invalid envelope, authentication failure, decode failure, or outer/inner
/// metadata mismatch.
pub fn open(
    room_key: &RoomKey,
    expected_sid: SessionId,
    recipient: Recipient,
    tracker: &mut SequenceTracker,
    envelope: &SealedEnvelopeV1,
) -> Result<SealedPayloadV1, EnvelopeError> {
    validate_structure(envelope)?;
    if envelope.sid != expected_sid {
        return Err(EnvelopeError::WrongRoom);
    }
    validate_recipient(envelope, recipient)?;
    tracker.check_fresh(envelope.sender, envelope.route, envelope.route_seq)?;

    let aad = canonical_aad(envelope)?;
    let plaintext = crypto::open(room_key, &envelope.nonce, &aad, &envelope.ciphertext)?;
    let payload = payload::decode(&plaintext).map_err(EnvelopeError::InvalidPayload)?;
    payload
        .validate_against(&envelope.metadata)
        .map_err(EnvelopeError::PayloadMetadata)?;

    tracker.commit(envelope.sender, envelope.route, envelope.route_seq);
    Ok(payload)
}

/// Serialize one envelope as `MXSH || u16_be(version) || postcard(envelope)`.
///
/// # Errors
///
/// Returns [`EnvelopeError`] when the envelope is invalid, postcard encoding
/// fails, or the complete binary frame exceeds the protocol cap.
pub fn encode(envelope: &SealedEnvelopeV1) -> Result<Vec<u8>, EnvelopeError> {
    validate_structure(envelope)?;
    let encoded = postcard::to_stdvec(envelope).map_err(EnvelopeError::InvalidPostcard)?;
    let frame_len = PREFIX_BYTES
        .checked_add(encoded.len())
        .ok_or(EnvelopeError::FrameTooLarge)?;
    if frame_len > SEALED_FRAME_MAX_BYTES {
        return Err(EnvelopeError::FrameTooLarge);
    }

    let mut frame = Vec::with_capacity(frame_len);
    frame.extend_from_slice(&MAGIC);
    frame.extend_from_slice(&SHARE_PROTOCOL_VERSION.to_be_bytes());
    frame.extend_from_slice(&encoded);
    Ok(frame)
}

/// Parse one bounded sealed binary frame without possessing its room key.
///
/// # Errors
///
/// Returns [`EnvelopeError`] for an oversized frame, invalid magic or version,
/// malformed postcard, trailing bytes, or invalid outer envelope metadata.
pub fn decode(frame: &[u8]) -> Result<SealedEnvelopeV1, EnvelopeError> {
    if frame.len() > SEALED_FRAME_MAX_BYTES {
        return Err(EnvelopeError::FrameTooLarge);
    }
    if frame.len() < PREFIX_BYTES || frame[..MAGIC.len()] != MAGIC {
        return Err(EnvelopeError::InvalidPrefix);
    }

    let received = u16::from_be_bytes([frame[MAGIC.len()], frame[MAGIC.len() + 1]]);
    if received != SHARE_PROTOCOL_VERSION {
        return Err(EnvelopeError::Version(ProtocolVersionError {
            expected: SHARE_PROTOCOL_VERSION,
            received,
        }));
    }

    let (envelope, trailing) = postcard::take_from_bytes(&frame[PREFIX_BYTES..])
        .map_err(EnvelopeError::InvalidPostcard)?;
    if !trailing.is_empty() {
        return Err(EnvelopeError::TrailingData);
    }
    validate_structure(&envelope)?;
    Ok(envelope)
}

/// Build the stable, explicit binary AAD for one envelope.
///
/// # Errors
///
/// Returns [`EnvelopeError`] when the outer envelope is structurally invalid.
pub fn canonical_aad(envelope: &SealedEnvelopeV1) -> Result<Vec<u8>, EnvelopeError> {
    validate_structure(envelope)?;
    let mut aad = Vec::with_capacity(256);
    append_field(&mut aad, 1, AAD_DOMAIN);
    append_field(&mut aad, 2, &MAGIC);
    append_field(&mut aad, 3, &SHARE_PROTOCOL_VERSION.to_be_bytes());
    append_field(&mut aad, 4, envelope.sid.as_bytes());
    append_sender(&mut aad, envelope.sender);
    append_field(&mut aad, 6, &[route_tag(envelope.route)]);
    append_field(&mut aad, 7, &envelope.route_seq.to_be_bytes());
    append_metadata(&mut aad, &envelope.metadata);
    Ok(aad)
}

fn seal_impl(
    room_key: &RoomKey,
    sid: SessionId,
    sender: SenderId,
    route_seq: u64,
    metadata: RouteMetadataV1,
    payload: &SealedPayloadV1,
    fixed_nonce: Option<Nonce>,
) -> Result<SealedEnvelopeV1, EnvelopeError> {
    let route = metadata.route();
    let mut envelope = SealedEnvelopeV1 {
        sid,
        sender,
        route,
        route_seq,
        metadata,
        nonce: [0; NONCE_BYTES],
        ciphertext: vec![0; TAG_BYTES],
    };
    validate_structure(&envelope)?;
    payload
        .validate_against(&envelope.metadata)
        .map_err(EnvelopeError::PayloadMetadata)?;
    let plaintext =
        Zeroizing::new(payload::encode(payload).map_err(EnvelopeError::InvalidPayload)?);
    let aad = canonical_aad(&envelope)?;
    let (nonce, ciphertext) = match fixed_nonce {
        Some(nonce) => {
            let ciphertext = crypto::seal_with_nonce(room_key, &nonce, &aad, &plaintext)?;
            (nonce, ciphertext)
        }
        None => crypto::seal(room_key, &aad, &plaintext)?,
    };
    envelope.nonce = nonce;
    envelope.ciphertext = ciphertext;
    Ok(envelope)
}

fn validate_structure(envelope: &SealedEnvelopeV1) -> Result<(), EnvelopeError> {
    if envelope.route_seq == 0 {
        return Err(EnvelopeError::InvalidSequence);
    }
    if envelope.route != envelope.metadata.route() {
        return Err(EnvelopeError::InvalidEnvelope);
    }
    envelope
        .metadata
        .validate()
        .map_err(EnvelopeError::PayloadMetadata)?;
    validate_sender_route(envelope.sender, &envelope.metadata)?;
    if envelope.ciphertext.len() > SEALED_FRAME_MAX_BYTES {
        return Err(EnvelopeError::FrameTooLarge);
    }
    if envelope.ciphertext.len() < TAG_BYTES {
        return Err(EnvelopeError::InvalidEnvelope);
    }
    Ok(())
}

fn validate_sender_route(
    sender: SenderId,
    metadata: &RouteMetadataV1,
) -> Result<(), EnvelopeError> {
    let route = metadata.route();
    let valid = match sender {
        SenderId::Host => matches!(
            route,
            SealedRoute::SessionInfo
                | SealedRoute::HostOutput
                | SealedRoute::TerminalResize
                | SealedRoute::TerminalSnapshotBegin
                | SealedRoute::TerminalSnapshotChunk
                | SealedRoute::TerminalSnapshotFinish
                | SealedRoute::AttachmentChunk
                | SealedRoute::AttachmentFinish
                | SealedRoute::AttachmentAck
                | SealedRoute::AttachmentResult
                | SealedRoute::FileFetchResponse
                | SealedRoute::ExecutionRequest
                | SealedRoute::CapabilityRequest
                | SealedRoute::TranscriptResponse
        ),
        SenderId::Joiner(_) => matches!(
            route,
            SealedRoute::TerminalSnapshotAck
                | SealedRoute::ViewerInput
                | SealedRoute::AttachmentOffer
                | SealedRoute::AttachmentChunk
                | SealedRoute::AttachmentFinish
                | SealedRoute::AttachmentAck
                | SealedRoute::AttachmentResult
                | SealedRoute::FileFetchRequest
                | SealedRoute::ExecutionCapabilities
                | SealedRoute::ExecutionEvent
                | SealedRoute::CapabilityEvent
                | SealedRoute::TranscriptRequest
        ),
    };
    if !valid {
        Err(EnvelopeError::InvalidSenderRoute)
    } else if let SenderId::Joiner(client_id) = sender
        && metadata
            .target_client_id()
            .is_some_and(|associated| associated != client_id)
    {
        Err(EnvelopeError::InvalidSenderRoute)
    } else {
        Ok(())
    }
}

fn validate_recipient(
    envelope: &SealedEnvelopeV1,
    recipient: Recipient,
) -> Result<(), EnvelopeError> {
    match (envelope.sender, recipient) {
        (SenderId::Joiner(_), Recipient::Host) => Ok(()),
        (SenderId::Host, Recipient::Joiner(client_id)) => {
            if envelope
                .metadata
                .target_client_id()
                .is_none_or(|target| target == client_id)
            {
                Ok(())
            } else {
                Err(EnvelopeError::WrongRecipient)
            }
        }
        (SenderId::Host, Recipient::Host) | (SenderId::Joiner(_), Recipient::Joiner(_)) => {
            Err(EnvelopeError::WrongRecipient)
        }
    }
}

fn append_field(output: &mut Vec<u8>, tag: u8, value: &[u8]) {
    output.push(tag);
    let length = u32::try_from(value.len()).unwrap_or(u32::MAX);
    output.extend_from_slice(&length.to_be_bytes());
    output.extend_from_slice(value);
}

fn append_sender(output: &mut Vec<u8>, sender: SenderId) {
    match sender {
        SenderId::Host => append_field(output, 5, &[1]),
        SenderId::Joiner(client_id) => {
            let mut value = Vec::with_capacity(1 + client_id.as_bytes().len());
            value.push(2);
            value.extend_from_slice(client_id.as_bytes());
            append_field(output, 5, &value);
        }
    }
}

const fn route_tag(route: SealedRoute) -> u8 {
    match route {
        SealedRoute::SessionInfo => 1,
        SealedRoute::HostOutput => 2,
        SealedRoute::TerminalResize => 3,
        SealedRoute::TerminalSnapshotBegin => 4,
        SealedRoute::TerminalSnapshotChunk => 5,
        SealedRoute::TerminalSnapshotFinish => 6,
        SealedRoute::TerminalSnapshotAck => 7,
        SealedRoute::ViewerInput => 8,
        SealedRoute::AttachmentOffer => 9,
        SealedRoute::AttachmentChunk => 10,
        SealedRoute::AttachmentFinish => 11,
        SealedRoute::AttachmentAck => 12,
        SealedRoute::AttachmentResult => 13,
        SealedRoute::FileFetchRequest => 14,
        SealedRoute::FileFetchResponse => 15,
        SealedRoute::ExecutionCapabilities => 16,
        SealedRoute::ExecutionRequest => 17,
        SealedRoute::ExecutionEvent => 18,
        SealedRoute::CapabilityRequest => 19,
        SealedRoute::CapabilityEvent => 20,
        SealedRoute::TranscriptRequest => 21,
        SealedRoute::TranscriptResponse => 22,
    }
}

fn append_metadata(output: &mut Vec<u8>, metadata: &RouteMetadataV1) {
    let mut value = Vec::with_capacity(96);
    value.push(route_tag(metadata.route()));
    match metadata {
        RouteMetadataV1::SessionInfo
        | RouteMetadataV1::ExecutionCapabilities
        | RouteMetadataV1::ExecutionEvent
        | RouteMetadataV1::CapabilityEvent
        | RouteMetadataV1::TranscriptRequest => {}
        RouteMetadataV1::HostOutput {
            terminal_seq,
            plaintext_len,
        } => {
            value.extend_from_slice(&terminal_seq.get().to_be_bytes());
            value.extend_from_slice(&plaintext_len.to_be_bytes());
        }
        RouteMetadataV1::TerminalResize { terminal_seq } => {
            value.extend_from_slice(&terminal_seq.get().to_be_bytes());
        }
        snapshot @ (RouteMetadataV1::TerminalSnapshotBegin { .. }
        | RouteMetadataV1::TerminalSnapshotChunk { .. }
        | RouteMetadataV1::TerminalSnapshotFinish { .. }
        | RouteMetadataV1::TerminalSnapshotAck { .. }) => {
            append_snapshot_metadata_fields(&mut value, snapshot);
        }
        RouteMetadataV1::ViewerInput { plaintext_len } => {
            value.extend_from_slice(&plaintext_len.to_be_bytes());
        }
        transfer @ (RouteMetadataV1::AttachmentOffer { .. }
        | RouteMetadataV1::AttachmentChunk { .. }
        | RouteMetadataV1::AttachmentFinish { .. }
        | RouteMetadataV1::AttachmentAck { .. }
        | RouteMetadataV1::AttachmentResult { .. }
        | RouteMetadataV1::FileFetchRequest { .. }
        | RouteMetadataV1::FileFetchResponse { .. }) => {
            append_transfer_metadata_fields(&mut value, transfer);
        }
        RouteMetadataV1::ExecutionRequest { target_client_id }
        | RouteMetadataV1::CapabilityRequest { target_client_id }
        | RouteMetadataV1::TranscriptResponse { target_client_id } => {
            value.extend_from_slice(target_client_id.as_bytes());
        }
    }
    append_field(output, 8, &value);
}

fn append_snapshot_metadata_fields(value: &mut Vec<u8>, metadata: &RouteMetadataV1) {
    match metadata {
        RouteMetadataV1::TerminalSnapshotBegin {
            snapshot_id,
            target_client_id,
            base_terminal_seq,
            format_version,
            compressed_size,
        } => {
            value.extend_from_slice(snapshot_id.as_bytes());
            value.extend_from_slice(target_client_id.as_bytes());
            value.extend_from_slice(&base_terminal_seq.get().to_be_bytes());
            value.extend_from_slice(&format_version.to_be_bytes());
            value.extend_from_slice(&compressed_size.to_be_bytes());
        }
        RouteMetadataV1::TerminalSnapshotChunk {
            snapshot_id,
            target_client_id,
            chunk_index,
            plaintext_len,
        } => {
            value.extend_from_slice(snapshot_id.as_bytes());
            value.extend_from_slice(target_client_id.as_bytes());
            value.extend_from_slice(&chunk_index.to_be_bytes());
            value.extend_from_slice(&plaintext_len.to_be_bytes());
        }
        RouteMetadataV1::TerminalSnapshotFinish {
            snapshot_id,
            target_client_id,
            total_chunks,
        } => {
            value.extend_from_slice(snapshot_id.as_bytes());
            value.extend_from_slice(target_client_id.as_bytes());
            value.extend_from_slice(&total_chunks.to_be_bytes());
        }
        RouteMetadataV1::TerminalSnapshotAck {
            snapshot_id,
            base_terminal_seq,
        } => {
            value.extend_from_slice(snapshot_id.as_bytes());
            value.extend_from_slice(&base_terminal_seq.get().to_be_bytes());
        }
        _ => unreachable!("snapshot AAD helper requires snapshot metadata"),
    }
}

fn append_transfer_metadata_fields(value: &mut Vec<u8>, metadata: &RouteMetadataV1) {
    match metadata {
        RouteMetadataV1::AttachmentOffer {
            transfer_id,
            declared_size,
        } => {
            value.extend_from_slice(transfer_id.as_bytes());
            value.extend_from_slice(&declared_size.to_be_bytes());
        }
        RouteMetadataV1::AttachmentChunk {
            transfer_id,
            client_id,
            chunk_index,
            plaintext_len,
        } => {
            value.extend_from_slice(transfer_id.as_bytes());
            value.extend_from_slice(client_id.as_bytes());
            value.extend_from_slice(&chunk_index.to_be_bytes());
            value.extend_from_slice(&plaintext_len.to_be_bytes());
        }
        RouteMetadataV1::AttachmentFinish {
            transfer_id,
            client_id,
        }
        | RouteMetadataV1::AttachmentResult {
            transfer_id,
            client_id,
        } => {
            value.extend_from_slice(transfer_id.as_bytes());
            value.extend_from_slice(client_id.as_bytes());
        }
        RouteMetadataV1::AttachmentAck {
            transfer_id,
            client_id,
            next_chunk_index,
            credit_chunks,
        } => {
            value.extend_from_slice(transfer_id.as_bytes());
            value.extend_from_slice(client_id.as_bytes());
            value.extend_from_slice(&next_chunk_index.to_be_bytes());
            value.extend_from_slice(&credit_chunks.to_be_bytes());
        }
        RouteMetadataV1::FileFetchRequest { transfer_id } => {
            value.extend_from_slice(transfer_id.as_bytes());
        }
        RouteMetadataV1::FileFetchResponse {
            transfer_id,
            client_id,
            declared_size,
        } => {
            value.extend_from_slice(transfer_id.as_bytes());
            value.extend_from_slice(client_id.as_bytes());
            match declared_size {
                Some(declared_size) => {
                    value.push(1);
                    value.extend_from_slice(&declared_size.to_be_bytes());
                }
                None => value.push(0),
            }
        }
        _ => unreachable!("transfer AAD helper requires transfer metadata"),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::{
        EnvelopeError, Recipient, SealedEnvelopeV1, SequenceTracker, canonical_aad, decode, encode,
        open, seal, seal_impl,
    };
    use crate::{
        SEALED_FRAME_MAX_BYTES, SHARE_PROTOCOL_VERSION,
        crypto::CryptoError,
        ids::{ClientId, RequestId, RoomKey, SessionId, SnapshotId, TransferId},
        payload::{
            AgentStatusV1, RouteMetadataV1, SealedPayloadV1, SealedRoute, SenderId, TerminalSeq,
            TranscriptReadV1, TranscriptRequestV1, TranscriptResponseV1, ValidationError,
        },
    };

    fn sid() -> SessionId {
        SessionId::from_bytes([1; 16])
    }

    fn joiner() -> ClientId {
        ClientId::from_bytes([2; 16])
    }

    fn key() -> RoomKey {
        RoomKey::from_bytes([3; 32])
    }

    fn viewer_input(sequence: u64, bytes: &[u8]) -> (SealedEnvelopeV1, SealedPayloadV1) {
        let payload = SealedPayloadV1::ViewerInput {
            bytes: bytes.to_vec(),
        };
        let metadata = RouteMetadataV1::ViewerInput {
            plaintext_len: u32::try_from(bytes.len()).unwrap(),
        };
        let envelope = seal_impl(
            &key(),
            sid(),
            SenderId::Joiner(joiner()),
            sequence,
            metadata,
            &payload,
            Some([4; 24]),
        )
        .unwrap();
        (envelope, payload)
    }

    #[test]
    fn seal_and_open_round_trip() {
        let (envelope, expected) = viewer_input(1, b"\x1b[A\x00\xff");
        let mut tracker = SequenceTracker::default();
        let actual = open(&key(), sid(), Recipient::Host, &mut tracker, &envelope).unwrap();
        assert_eq!(actual, expected);
        assert_eq!(
            tracker.highest(SenderId::Joiner(joiner()), SealedRoute::ViewerInput),
            Some(1)
        );
    }

    #[test]
    fn wrong_room_key_fails_without_advancing_sequence() {
        let (envelope, _) = viewer_input(1, b"x");
        let mut tracker = SequenceTracker::default();
        assert!(matches!(
            open(
                &RoomKey::from_bytes([9; 32]),
                sid(),
                Recipient::Host,
                &mut tracker,
                &envelope
            ),
            Err(EnvelopeError::Crypto(CryptoError::Authentication))
        ));
        assert_eq!(
            tracker.highest(SenderId::Joiner(joiner()), SealedRoute::ViewerInput),
            None
        );
        open(&key(), sid(), Recipient::Host, &mut tracker, &envelope).unwrap();
    }

    #[test]
    fn tampered_outer_fields_or_ciphertext_fail_authentication() {
        let (original, _) = viewer_input(1, b"abc");
        let mut cases = Vec::new();

        let mut changed = original.clone();
        changed.sid = SessionId::from_bytes([8; 16]);
        cases.push(changed);

        let mut changed = original.clone();
        changed.sender = SenderId::Joiner(ClientId::from_bytes([8; 16]));
        cases.push(changed);

        let mut changed = original.clone();
        changed.route_seq = 2;
        cases.push(changed);

        let mut changed = original.clone();
        changed.metadata = RouteMetadataV1::ViewerInput { plaintext_len: 2 };
        cases.push(changed);

        let mut changed = original.clone();
        changed.ciphertext[0] ^= 1;
        cases.push(changed);

        for envelope in cases {
            let expected_sid = envelope.sid;
            let mut tracker = SequenceTracker::default();
            assert!(matches!(
                open(
                    &key(),
                    expected_sid,
                    Recipient::Host,
                    &mut tracker,
                    &envelope
                ),
                Err(EnvelopeError::Crypto(CryptoError::Authentication))
            ));
        }

        let mut changed_route = original;
        changed_route.route = SealedRoute::AttachmentOffer;
        assert!(matches!(
            canonical_aad(&changed_route),
            Err(EnvelopeError::InvalidEnvelope)
        ));
    }

    #[test]
    fn sealed_binary_envelope_and_payload_round_trip() {
        let (envelope, expected) = viewer_input(3, b"raw input");
        let decoded = decode(&encode(&envelope).unwrap()).unwrap();
        assert_eq!(decoded, envelope);
        let mut tracker = SequenceTracker::default();
        assert_eq!(
            open(&key(), sid(), Recipient::Host, &mut tracker, &decoded).unwrap(),
            expected
        );
    }

    #[test]
    fn sealed_prefix_rejects_wrong_magic_or_version_before_postcard_decode() {
        let mut wrong_magic = b"NOPE\x00\x01garbage".to_vec();
        assert!(matches!(
            decode(&wrong_magic),
            Err(EnvelopeError::InvalidPrefix)
        ));

        wrong_magic[..4].copy_from_slice(b"MXSH");
        wrong_magic[4..6].copy_from_slice(&(SHARE_PROTOCOL_VERSION + 1).to_be_bytes());
        assert!(matches!(
            decode(&wrong_magic),
            Err(EnvelopeError::Version(_))
        ));
    }

    #[test]
    fn sealed_decoder_rejects_trailing_or_oversized_frames() {
        let (envelope, _) = viewer_input(1, b"x");
        let mut trailing = encode(&envelope).unwrap();
        trailing.push(0);
        assert!(matches!(
            decode(&trailing),
            Err(EnvelopeError::TrailingData)
        ));

        let oversized = vec![0; SEALED_FRAME_MAX_BYTES + 1];
        assert!(matches!(
            decode(&oversized),
            Err(EnvelopeError::FrameTooLarge)
        ));
    }

    #[test]
    fn outer_route_must_match_decrypted_payload_variant() {
        let payload = SealedPayloadV1::ViewerInput {
            bytes: b"x".to_vec(),
        };
        assert!(matches!(
            seal(
                &key(),
                sid(),
                SenderId::Joiner(joiner()),
                1,
                RouteMetadataV1::AttachmentOffer {
                    transfer_id: TransferId::from_bytes([5; 16]),
                    declared_size: 1,
                },
                &payload
            ),
            Err(EnvelopeError::PayloadMetadata(
                ValidationError::RouteMismatch
            ))
        ));
    }

    #[test]
    fn sequence_tracker_rejects_duplicate_and_stale_route_sequence() {
        let (third, _) = viewer_input(3, b"third");
        let (duplicate, _) = viewer_input(3, b"duplicate");
        let (stale, _) = viewer_input(2, b"stale");
        let mut tracker = SequenceTracker::default();

        open(&key(), sid(), Recipient::Host, &mut tracker, &third).unwrap();
        assert!(matches!(
            open(&key(), sid(), Recipient::Host, &mut tracker, &duplicate),
            Err(EnvelopeError::InvalidSequence)
        ));
        assert!(matches!(
            open(&key(), sid(), Recipient::Host, &mut tracker, &stale),
            Err(EnvelopeError::InvalidSequence)
        ));
    }

    #[test]
    fn broker_sequence_acceptance_enforces_bound_room_and_sender() {
        let (envelope, _) = viewer_input(1, b"x");
        let bound_sender = SenderId::Joiner(joiner());
        let mut tracker = SequenceTracker::default();

        assert!(matches!(
            tracker.accept_bound(SessionId::from_bytes([9; 16]), bound_sender, &envelope),
            Err(EnvelopeError::WrongRoom)
        ));
        assert!(matches!(
            tracker.accept_bound(
                sid(),
                SenderId::Joiner(ClientId::from_bytes([9; 16])),
                &envelope
            ),
            Err(EnvelopeError::WrongSender)
        ));
        assert_eq!(
            tracker.highest(bound_sender, SealedRoute::ViewerInput),
            None
        );

        tracker
            .accept_bound(sid(), bound_sender, &envelope)
            .unwrap();
        assert!(matches!(
            tracker.accept_bound(sid(), bound_sender, &envelope),
            Err(EnvelopeError::InvalidSequence)
        ));
    }

    #[test]
    fn oversized_ciphertext_is_rejected_before_authentication() {
        let (mut envelope, _) = viewer_input(1, b"x");
        envelope.ciphertext = vec![0; SEALED_FRAME_MAX_BYTES + 1];
        let mut tracker = SequenceTracker::default();
        assert!(matches!(
            open(&key(), sid(), Recipient::Host, &mut tracker, &envelope),
            Err(EnvelopeError::FrameTooLarge)
        ));
    }

    #[test]
    fn different_routes_have_independent_sequence_spaces() {
        let (input, _) = viewer_input(8, b"x");
        let ack_payload = SealedPayloadV1::TerminalSnapshotAck {
            snapshot_id: SnapshotId::from_bytes([6; 16]),
            base_terminal_seq: TerminalSeq::new(10),
        };
        let ack = seal_impl(
            &key(),
            sid(),
            SenderId::Joiner(joiner()),
            1,
            RouteMetadataV1::TerminalSnapshotAck {
                snapshot_id: SnapshotId::from_bytes([6; 16]),
                base_terminal_seq: TerminalSeq::new(10),
            },
            &ack_payload,
            Some([7; 24]),
        )
        .unwrap();
        let mut tracker = SequenceTracker::default();

        open(&key(), sid(), Recipient::Host, &mut tracker, &input).unwrap();
        open(&key(), sid(), Recipient::Host, &mut tracker, &ack).unwrap();
    }

    #[test]
    fn recipient_and_sender_routes_are_enforced() {
        let host_payload = SealedPayloadV1::SessionInfo {
            title: "shared".into(),
            tool: "claude".into(),
            metadata: Box::new(crate::payload::SessionMetadataV1::default()),
        };
        let host_envelope = seal_impl(
            &key(),
            sid(),
            SenderId::Host,
            1,
            RouteMetadataV1::SessionInfo,
            &host_payload,
            Some([8; 24]),
        )
        .unwrap();
        let mut tracker = SequenceTracker::default();
        open(
            &key(),
            sid(),
            Recipient::Joiner(joiner()),
            &mut tracker,
            &host_envelope,
        )
        .unwrap();

        let mut tracker = SequenceTracker::default();
        assert!(matches!(
            open(&key(), sid(), Recipient::Host, &mut tracker, &host_envelope),
            Err(EnvelopeError::WrongRecipient)
        ));
    }

    #[test]
    fn targeted_host_frame_rejects_the_wrong_joiner() {
        let transfer_id = TransferId::from_bytes([10; 16]);
        let target = joiner();
        let payload = SealedPayloadV1::AttachmentAck {
            transfer_id,
            next_chunk_index: 1,
            credit_chunks: 2,
        };
        let envelope = seal_impl(
            &key(),
            sid(),
            SenderId::Host,
            1,
            RouteMetadataV1::AttachmentAck {
                transfer_id,
                client_id: target,
                next_chunk_index: 1,
                credit_chunks: 2,
            },
            &payload,
            Some([11; 24]),
        )
        .unwrap();
        let mut tracker = SequenceTracker::default();
        assert!(matches!(
            open(
                &key(),
                sid(),
                Recipient::Joiner(ClientId::from_bytes([12; 16])),
                &mut tracker,
                &envelope
            ),
            Err(EnvelopeError::WrongRecipient)
        ));
    }

    #[test]
    fn joiner_attachment_metadata_must_bind_its_assigned_client_id() {
        let transfer_id = TransferId::from_bytes([13; 16]);
        let payload = SealedPayloadV1::AttachmentChunk {
            transfer_id,
            chunk_index: 0,
            bytes: vec![1],
        };
        let result = seal_impl(
            &key(),
            sid(),
            SenderId::Joiner(joiner()),
            1,
            RouteMetadataV1::AttachmentChunk {
                transfer_id,
                client_id: ClientId::from_bytes([14; 16]),
                chunk_index: 0,
                plaintext_len: 1,
            },
            &payload,
            Some([15; 24]),
        );
        assert!(matches!(result, Err(EnvelopeError::InvalidSenderRoute)));
    }

    fn transcript_request() -> SealedPayloadV1 {
        SealedPayloadV1::TranscriptRequest {
            request: TranscriptRequestV1 {
                request_id: RequestId::from_bytes([16; 16]),
                binding: Some("abc".into()),
                offset: 0,
                max_bytes: 0,
            },
        }
    }

    fn transcript_response() -> SealedPayloadV1 {
        SealedPayloadV1::TranscriptResponse {
            response: TranscriptResponseV1 {
                request_id: RequestId::from_bytes([16; 16]),
                binding: Some("abc".into()),
                status: Some(AgentStatusV1::Idle),
                input_idle_ms: None,
                read: TranscriptReadV1::Bytes {
                    file_len: 3,
                    bytes: Vec::new(),
                },
            },
        }
    }

    #[test]
    fn transcript_requests_go_from_a_joiner_to_the_host_only() {
        let envelope = seal_impl(
            &key(),
            sid(),
            SenderId::Joiner(joiner()),
            1,
            RouteMetadataV1::TranscriptRequest,
            &transcript_request(),
            Some([17; 24]),
        )
        .unwrap();
        let mut tracker = SequenceTracker::default();
        assert_eq!(
            open(&key(), sid(), Recipient::Host, &mut tracker, &envelope).unwrap(),
            transcript_request()
        );
        let mut tracker = SequenceTracker::default();
        assert!(matches!(
            open(
                &key(),
                sid(),
                Recipient::Joiner(joiner()),
                &mut tracker,
                &envelope
            ),
            Err(EnvelopeError::WrongRecipient)
        ));
        assert!(matches!(
            seal(
                &key(),
                sid(),
                SenderId::Host,
                1,
                RouteMetadataV1::TranscriptRequest,
                &transcript_request(),
            ),
            Err(EnvelopeError::InvalidSenderRoute)
        ));
    }

    #[test]
    fn transcript_responses_reach_only_the_joiner_that_asked() {
        let metadata = RouteMetadataV1::TranscriptResponse {
            target_client_id: joiner(),
        };
        let envelope = seal_impl(
            &key(),
            sid(),
            SenderId::Host,
            1,
            metadata.clone(),
            &transcript_response(),
            Some([18; 24]),
        )
        .unwrap();
        let mut tracker = SequenceTracker::default();
        assert_eq!(
            open(
                &key(),
                sid(),
                Recipient::Joiner(joiner()),
                &mut tracker,
                &envelope
            )
            .unwrap(),
            transcript_response()
        );
        for recipient in [
            Recipient::Joiner(ClientId::from_bytes([19; 16])),
            Recipient::Host,
        ] {
            let mut tracker = SequenceTracker::default();
            assert!(matches!(
                open(&key(), sid(), recipient, &mut tracker, &envelope),
                Err(EnvelopeError::WrongRecipient)
            ));
        }
        assert!(matches!(
            seal(
                &key(),
                sid(),
                SenderId::Joiner(joiner()),
                1,
                metadata,
                &transcript_response(),
            ),
            Err(EnvelopeError::InvalidSenderRoute)
        ));
    }

    fn route_metadata_samples() -> [RouteMetadataV1; 22] {
        [
            RouteMetadataV1::SessionInfo,
            RouteMetadataV1::HostOutput {
                terminal_seq: TerminalSeq::new(1),
                plaintext_len: 1,
            },
            RouteMetadataV1::TerminalResize {
                terminal_seq: TerminalSeq::new(2),
            },
            RouteMetadataV1::TerminalSnapshotBegin {
                snapshot_id: SnapshotId::from_bytes([1; 16]),
                target_client_id: joiner(),
                base_terminal_seq: TerminalSeq::new(2),
                format_version: crate::SNAPSHOT_FORMAT_VERSION,
                compressed_size: 1,
            },
            RouteMetadataV1::TerminalSnapshotChunk {
                snapshot_id: SnapshotId::from_bytes([1; 16]),
                target_client_id: joiner(),
                chunk_index: 0,
                plaintext_len: 1,
            },
            RouteMetadataV1::TerminalSnapshotFinish {
                snapshot_id: SnapshotId::from_bytes([1; 16]),
                target_client_id: joiner(),
                total_chunks: 1,
            },
            RouteMetadataV1::TerminalSnapshotAck {
                snapshot_id: SnapshotId::from_bytes([1; 16]),
                base_terminal_seq: TerminalSeq::new(2),
            },
            RouteMetadataV1::ViewerInput { plaintext_len: 1 },
            RouteMetadataV1::AttachmentOffer {
                transfer_id: TransferId::from_bytes([1; 16]),
                declared_size: 1,
            },
            RouteMetadataV1::AttachmentChunk {
                transfer_id: TransferId::from_bytes([1; 16]),
                client_id: joiner(),
                chunk_index: 0,
                plaintext_len: 1,
            },
            RouteMetadataV1::AttachmentFinish {
                transfer_id: TransferId::from_bytes([1; 16]),
                client_id: joiner(),
            },
            RouteMetadataV1::AttachmentAck {
                transfer_id: TransferId::from_bytes([1; 16]),
                client_id: joiner(),
                next_chunk_index: 0,
                credit_chunks: 1,
            },
            RouteMetadataV1::AttachmentResult {
                transfer_id: TransferId::from_bytes([1; 16]),
                client_id: joiner(),
            },
            RouteMetadataV1::FileFetchRequest {
                transfer_id: TransferId::from_bytes([2; 16]),
            },
            RouteMetadataV1::FileFetchResponse {
                transfer_id: TransferId::from_bytes([2; 16]),
                client_id: joiner(),
                declared_size: Some(1),
            },
            RouteMetadataV1::ExecutionCapabilities,
            RouteMetadataV1::ExecutionRequest {
                target_client_id: joiner(),
            },
            RouteMetadataV1::ExecutionEvent,
            RouteMetadataV1::CapabilityRequest {
                target_client_id: joiner(),
            },
            RouteMetadataV1::CapabilityEvent,
            RouteMetadataV1::TranscriptRequest,
            RouteMetadataV1::TranscriptResponse {
                target_client_id: joiner(),
            },
        ]
    }

    #[test]
    fn aad_bytes_are_stable_for_each_route_variant() {
        let (envelope, _) = viewer_input(0x0102_0304_0506_0708, b"x");
        let aad = canonical_aad(&envelope).unwrap();
        assert_eq!(&aad[..5], &[1, 0, 0, 0, 20]);
        assert!(aad.windows(4).any(|window| window == b"MXSH"));
        assert!(
            aad.windows(8)
                .any(|window| { window == 0x0102_0304_0506_0708_u64.to_be_bytes() })
        );

        let routes = route_metadata_samples();
        let tags: Vec<_> = routes
            .iter()
            .map(|metadata| {
                let sender = if matches!(
                    metadata.route(),
                    SealedRoute::TerminalSnapshotAck
                        | SealedRoute::ViewerInput
                        | SealedRoute::AttachmentOffer
                        | SealedRoute::AttachmentChunk
                        | SealedRoute::AttachmentFinish
                        | SealedRoute::FileFetchRequest
                        | SealedRoute::ExecutionCapabilities
                        | SealedRoute::ExecutionEvent
                        | SealedRoute::CapabilityEvent
                        | SealedRoute::TranscriptRequest
                ) {
                    SenderId::Joiner(joiner())
                } else {
                    SenderId::Host
                };
                let candidate = SealedEnvelopeV1 {
                    sid: sid(),
                    sender,
                    route: metadata.route(),
                    route_seq: 1,
                    metadata: metadata.clone(),
                    nonce: [0; 24],
                    ciphertext: vec![0; 16],
                };
                canonical_aad(&candidate).unwrap()
            })
            .collect();
        for pair in tags.windows(2) {
            assert_ne!(pair[0], pair[1]);
        }
    }
}
