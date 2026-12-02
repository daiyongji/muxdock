//! P-256 ECDH, HKDF-SHA256 and AES-256-GCM with browser Web Crypto encodings.
//!
//! Every connection includes fresh nonces from BOTH endpoints, in addition to
//! the relay routing ID. A malicious relay cannot restore an old channel by
//! replaying its connection ID. The invite pins the Host's static public key;
//! the Host binds the authenticated device key to project capabilities.

use aes_gcm::{
    Aes256Gcm,
    aead::{Aead, KeyInit, Payload, array::Array},
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use hkdf::{
    Hkdf,
    hmac::{Hmac, Mac},
};
use p256::{PublicKey, SecretKey, ecdh::diffie_hellman, elliptic_curve::sec1::ToSec1Point};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{error::Error, fmt};
use zeroize::Zeroizing;

use crate::PLAINTEXT_MAX_BYTES;

const DATA_DOMAIN: &[u8] = b"muxdock-project/data/v1\0";
const PROOF_DOMAIN: &[u8] = b"muxdock-project/host-proof/v1\0";
const HOST_DIRECTION: &[u8] = b"host-to-peer";
const PEER_DIRECTION: &[u8] = b"peer-to-host";
// Well below JavaScript's safe-integer boundary and bounded AES-GCM key usage.
const MAX_CHANNEL_FRAMES: u64 = 1 << 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CryptoError {
    Random,
    InvalidKey,
    InvalidEncoding,
    Authentication,
    Replay,
    TooLarge,
    Exhausted,
}

impl fmt::Display for CryptoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Random => "operating-system randomness unavailable",
            Self::InvalidKey => "invalid P-256 key",
            Self::InvalidEncoding => "invalid cryptographic frame encoding",
            Self::Authentication => "frame authentication failed",
            Self::Replay => "unexpected or replayed frame sequence",
            Self::TooLarge => "encrypted frame exceeds size limit",
            Self::Exhausted => "channel sequence exhausted; reconnect required",
        })
    }
}
impl Error for CryptoError {}

/// A persistent P-256 identity. Secret material is deliberately not Debug/Serialize.
pub struct KeyPair {
    secret: SecretKey,
}

impl KeyPair {
    /// Generate an identity from the operating-system random source.
    /// # Errors
    /// Returns an error if OS randomness is unavailable.
    pub fn generate() -> Result<Self, CryptoError> {
        loop {
            let mut bytes = Zeroizing::new([0_u8; 32]);
            getrandom::fill(bytes.as_mut()).map_err(|_| CryptoError::Random)?;
            if let Ok(secret) = SecretKey::from_slice(bytes.as_ref()) {
                return Ok(Self { secret });
            }
        }
    }

    /// Import a 32-byte big-endian P-256 secret scalar.
    /// # Errors
    /// Rejects invalid scalars or lengths.
    pub fn from_secret_bytes(bytes: &[u8]) -> Result<Self, CryptoError> {
        if bytes.len() != 32 {
            return Err(CryptoError::InvalidKey);
        }
        SecretKey::from_slice(bytes)
            .map(|secret| Self { secret })
            .map_err(|_| CryptoError::InvalidKey)
    }

    /// Export for owner-only persistence. Never log or send these bytes.
    #[must_use]
    pub fn secret_bytes(&self) -> Zeroizing<[u8; 32]> {
        Zeroizing::new(self.secret.to_bytes().into())
    }

    /// Canonical SEC1 uncompressed point, encoded as 130 lowercase hex characters.
    #[must_use]
    pub fn public_key_hex(&self) -> String {
        encode_hex(self.secret.public_key().to_sec1_point(false).as_bytes())
    }

    /// Prove this Host identity to a relay's one-time challenge.
    /// # Errors
    /// Rejects malformed relay keys/challenges.
    pub fn prove_host(
        &self,
        ephemeral_public_key: &str,
        challenge: &str,
    ) -> Result<String, CryptoError> {
        let ephemeral = parse_public_key(ephemeral_public_key)?;
        let context = proof_context(&self.public_key_hex(), ephemeral_public_key, challenge)?;
        let shared = diffie_hellman(self.secret.to_nonzero_scalar(), ephemeral.as_affine());
        let key = derive_key(shared.raw_secret_bytes().as_ref(), &context, PROOF_DOMAIN)?;
        let mut mac =
            Hmac::<Sha256>::new_from_slice(key.as_ref()).map_err(|_| CryptoError::InvalidKey)?;
        mac.update(&context);
        Ok(STANDARD.encode(mac.finalize().into_bytes()))
    }
}

/// Relay-side, one-use registration challenge. Consume it for verification.
pub struct HostChallenge {
    secret: KeyPair,
    pub ephemeral_public_key: String,
    pub challenge: String,
}

impl HostChallenge {
    /// Create a one-time relay challenge.
    /// # Errors
    /// Returns an error if OS randomness is unavailable.
    pub fn generate() -> Result<Self, CryptoError> {
        let secret = KeyPair::generate()?;
        Ok(Self {
            ephemeral_public_key: secret.public_key_hex(),
            challenge: random_secret()?,
            secret,
        })
    }

    /// Authenticate a Host once; even a failed verification consumes this challenge.
    /// # Errors
    /// Rejects invalid keys, malformed proofs, or proofs for another challenge.
    pub fn verify(self, host_public_key: &str, proof: &str) -> Result<(), CryptoError> {
        let host_public = parse_public_key(host_public_key)?;
        let context = proof_context(host_public_key, &self.ephemeral_public_key, &self.challenge)?;
        let shared = diffie_hellman(
            self.secret.secret.to_nonzero_scalar(),
            host_public.as_affine(),
        );
        let key = derive_key(shared.raw_secret_bytes().as_ref(), &context, PROOF_DOMAIN)?;
        let decoded = decode_base64(proof, 32)?;
        let mut mac =
            Hmac::<Sha256>::new_from_slice(key.as_ref()).map_err(|_| CryptoError::InvalidKey)?;
        mac.update(&context);
        mac.verify_slice(&decoded)
            .map_err(|_| CryptoError::Authentication)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelContext {
    /// Relay-generated 32-byte hex routing ID.
    pub connection_id: String,
    /// Fresh peer-generated 32-byte hex nonce, not reused on reconnect.
    pub peer_nonce: String,
    /// Fresh Host-generated 32-byte hex nonce, not reused on reconnect.
    pub host_nonce: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChannelSide {
    Host,
    Peer,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SealedFrame {
    pub seq: u64,
    /// Standard base64, exactly 12 decoded bytes.
    pub nonce: String,
    /// Standard base64; encrypted plaintext followed by the 16-byte GCM tag.
    pub ciphertext: String,
}

/// One ordered connection. No Clone/Serialize: copying counters could permit replay.
pub struct SecureChannel {
    send_key: Zeroizing<[u8; 32]>,
    receive_key: Zeroizing<[u8; 32]>,
    context: Vec<u8>,
    side: ChannelSide,
    send_seq: u64,
    receive_seq: u64,
}

impl SecureChannel {
    /// Create the Host end after generating a fresh `context.host_nonce`.
    /// # Errors
    /// Rejects malformed keys, IDs or endpoint nonces.
    pub fn new_host(
        host: &KeyPair,
        device_public_key: &str,
        context: &ChannelContext,
    ) -> Result<Self, CryptoError> {
        Self::new(host, device_public_key, context, ChannelSide::Host)
    }

    /// Create the peer end after generating a fresh `context.peer_nonce`.
    /// # Errors
    /// Rejects malformed keys, IDs or endpoint nonces.
    pub fn new_peer(
        device: &KeyPair,
        host_public_key: &str,
        context: &ChannelContext,
    ) -> Result<Self, CryptoError> {
        Self::new(device, host_public_key, context, ChannelSide::Peer)
    }

    fn new(
        local: &KeyPair,
        remote_public: &str,
        context: &ChannelContext,
        side: ChannelSide,
    ) -> Result<Self, CryptoError> {
        let remote = parse_public_key(remote_public)?;
        let local_public = local.public_key_hex();
        let (host_public, device_public) = match side {
            ChannelSide::Host => (local_public.as_str(), remote_public),
            ChannelSide::Peer => (remote_public, local_public.as_str()),
        };
        let mut binding = DATA_DOMAIN.to_vec();
        let host_bytes = decode_hex(host_public, 65)?;
        binding.extend_from_slice(&Sha256::digest(&host_bytes));
        binding.extend_from_slice(&host_bytes);
        binding.extend_from_slice(&decode_hex(device_public, 65)?);
        binding.extend_from_slice(&decode_hex(&context.connection_id, 32)?);
        binding.extend_from_slice(&decode_hex(&context.peer_nonce, 32)?);
        binding.extend_from_slice(&decode_hex(&context.host_nonce, 32)?);
        let shared = diffie_hellman(local.secret.to_nonzero_scalar(), remote.as_affine());
        let host_key = derive_key(shared.raw_secret_bytes().as_ref(), &binding, HOST_DIRECTION)?;
        let peer_key = derive_key(shared.raw_secret_bytes().as_ref(), &binding, PEER_DIRECTION)?;
        let (send_key, receive_key) = match side {
            ChannelSide::Host => (host_key, peer_key),
            ChannelSide::Peer => (peer_key, host_key),
        };
        Ok(Self {
            send_key,
            receive_key,
            context: binding,
            side,
            send_seq: 0,
            receive_seq: 0,
        })
    }

    /// Encrypt the next ordered frame with an independent random nonce.
    /// # Errors
    /// Rejects oversized payloads, exhaustion, or OS random failures.
    pub fn seal(&mut self, plaintext: &[u8]) -> Result<SealedFrame, CryptoError> {
        if plaintext.len() > PLAINTEXT_MAX_BYTES {
            return Err(CryptoError::TooLarge);
        }
        if self.send_seq >= MAX_CHANNEL_FRAMES {
            return Err(CryptoError::Exhausted);
        }
        let mut nonce = [0_u8; 12];
        getrandom::fill(&mut nonce).map_err(|_| CryptoError::Random)?;
        let aad = self.aad(true, self.send_seq);
        let cipher = Aes256Gcm::new_from_slice(self.send_key.as_ref())
            .map_err(|_| CryptoError::InvalidKey)?;
        let ciphertext = cipher
            .encrypt(
                &Array(nonce),
                Payload {
                    msg: plaintext,
                    aad: &aad,
                },
            )
            .map_err(|_| CryptoError::Authentication)?;
        let frame = SealedFrame {
            seq: self.send_seq,
            nonce: STANDARD.encode(nonce),
            ciphertext: STANDARD.encode(ciphertext),
        };
        self.send_seq += 1;
        Ok(frame)
    }

    /// Authenticate the expected frame. Failure never advances replay state.
    /// # Errors
    /// Rejects replay, gaps, wrong keys/context, corruption or oversized frames.
    pub fn open(&mut self, frame: &SealedFrame) -> Result<Zeroizing<Vec<u8>>, CryptoError> {
        if self.receive_seq >= MAX_CHANNEL_FRAMES {
            return Err(CryptoError::Exhausted);
        }
        if frame.seq != self.receive_seq {
            return Err(CryptoError::Replay);
        }
        let nonce: [u8; 12] = decode_base64(&frame.nonce, 12)?
            .try_into()
            .map_err(|_| CryptoError::InvalidEncoding)?;
        let ciphertext = decode_base64(&frame.ciphertext, PLAINTEXT_MAX_BYTES + 16)?;
        let aad = self.aad(false, frame.seq);
        let cipher = Aes256Gcm::new_from_slice(self.receive_key.as_ref())
            .map_err(|_| CryptoError::InvalidKey)?;
        let plaintext = cipher
            .decrypt(
                &Array(nonce),
                Payload {
                    msg: &ciphertext,
                    aad: &aad,
                },
            )
            .map_err(|_| CryptoError::Authentication)?;
        self.receive_seq += 1;
        Ok(Zeroizing::new(plaintext))
    }

    fn aad(&self, sending: bool, seq: u64) -> Vec<u8> {
        let host_to_peer = (self.side == ChannelSide::Host) == sending;
        let mut aad = self.context.clone();
        aad.push(u8::from(host_to_peer));
        aad.extend_from_slice(&seq.to_be_bytes());
        aad
    }
}

/// Derive the stable routing ID from canonical uncompressed SEC1 bytes.
/// # Errors
/// Rejects malformed/compressed/off-curve points.
pub fn host_id(public_key: &str) -> Result<String, CryptoError> {
    let parsed = parse_public_key(public_key)?;
    Ok(encode_hex(&Sha256::digest(
        parsed.to_sec1_point(false).as_bytes(),
    )))
}

/// Generate 256 random bits as lowercase hex, suitable for IDs and capabilities.
/// # Errors
/// Returns an error if OS randomness is unavailable.
pub fn random_secret() -> Result<String, CryptoError> {
    let mut bytes = Zeroizing::new([0_u8; 32]);
    getrandom::fill(bytes.as_mut()).map_err(|_| CryptoError::Random)?;
    Ok(encode_hex(bytes.as_ref()))
}

fn parse_public_key(hex: &str) -> Result<PublicKey, CryptoError> {
    let bytes = decode_hex(hex, 65)?;
    if bytes[0] != 4 {
        return Err(CryptoError::InvalidKey);
    }
    PublicKey::from_sec1_bytes(&bytes).map_err(|_| CryptoError::InvalidKey)
}

fn proof_context(
    host_public: &str,
    ephemeral_public: &str,
    challenge: &str,
) -> Result<Vec<u8>, CryptoError> {
    let mut context = PROOF_DOMAIN.to_vec();
    context.extend_from_slice(&decode_hex(host_public, 65)?);
    context.extend_from_slice(&decode_hex(ephemeral_public, 65)?);
    context.extend_from_slice(&decode_hex(challenge, 32)?);
    Ok(context)
}

fn derive_key(
    shared: &[u8],
    context: &[u8],
    info: &[u8],
) -> Result<Zeroizing<[u8; 32]>, CryptoError> {
    let salt = Sha256::digest(context);
    let hkdf = Hkdf::<Sha256>::new(Some(&salt), shared);
    let mut key = Zeroizing::new([0_u8; 32]);
    hkdf.expand(info, key.as_mut())
        .map_err(|_| CryptoError::InvalidKey)?;
    Ok(key)
}

fn decode_base64(text: &str, max: usize) -> Result<Vec<u8>, CryptoError> {
    if text.len() > max.div_ceil(3) * 4 {
        return Err(CryptoError::TooLarge);
    }
    let decoded = STANDARD
        .decode(text)
        .map_err(|_| CryptoError::InvalidEncoding)?;
    if decoded.len() > max {
        return Err(CryptoError::TooLarge);
    }
    Ok(decoded)
}

pub(crate) fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut text = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        text.push(char::from(HEX[usize::from(byte >> 4)]));
        text.push(char::from(HEX[usize::from(byte & 15)]));
    }
    text
}

pub(crate) fn decode_hex(text: &str, bytes: usize) -> Result<Vec<u8>, CryptoError> {
    if text.len() != bytes * 2 {
        return Err(CryptoError::InvalidEncoding);
    }
    text.as_bytes()
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| {
            let high = char::from(pair[0])
                .to_digit(16)
                .ok_or(CryptoError::InvalidEncoding)?;
            let low = char::from(pair[1])
                .to_digit(16)
                .ok_or(CryptoError::InvalidEncoding)?;
            u8::try_from(high * 16 + low).map_err(|_| CryptoError::InvalidEncoding)
        })
        .collect()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn context() -> ChannelContext {
        ChannelContext {
            connection_id: random_secret().unwrap(),
            peer_nonce: random_secret().unwrap(),
            host_nonce: random_secret().unwrap(),
        }
    }

    fn pair() -> (SecureChannel, SecureChannel) {
        let host = KeyPair::generate().unwrap();
        let peer = KeyPair::generate().unwrap();
        let context = context();
        (
            SecureChannel::new_host(&host, &peer.public_key_hex(), &context).unwrap(),
            SecureChannel::new_peer(&peer, &host.public_key_hex(), &context).unwrap(),
        )
    }

    #[test]
    fn both_directions_authenticate_but_reflection_and_replay_fail() {
        let (mut host, mut peer) = pair();
        let request = peer.seal(b"create session").unwrap();
        assert!(peer.open(&request).is_err());
        assert_eq!(host.open(&request).unwrap().as_slice(), b"create session");
        assert_eq!(host.open(&request).unwrap_err(), CryptoError::Replay);
        let response = host.seal(b"session started").unwrap();
        assert_eq!(peer.open(&response).unwrap().as_slice(), b"session started");
        assert_ne!(host.send_key.as_ref(), host.receive_key.as_ref());
    }

    #[test]
    fn tampering_does_not_advance_receive_counter() {
        let (mut host, mut peer) = pair();
        let valid = peer.seal(b"original").unwrap();
        let mut tampered = valid.clone();
        let mut bytes = STANDARD.decode(&tampered.ciphertext).unwrap();
        bytes[0] ^= 1;
        tampered.ciphertext = STANDARD.encode(bytes);
        assert_eq!(
            host.open(&tampered).unwrap_err(),
            CryptoError::Authentication
        );
        tampered = valid.clone();
        tampered.seq = 10;
        assert_eq!(host.open(&tampered).unwrap_err(), CryptoError::Replay);
        tampered = valid.clone();
        tampered.nonce = STANDARD.encode([0; 12]);
        assert_eq!(
            host.open(&tampered).unwrap_err(),
            CryptoError::Authentication
        );
        assert_eq!(host.open(&valid).unwrap().as_slice(), b"original");
    }

    #[test]
    fn relay_reusing_connection_id_cannot_replay_across_endpoint_handshakes() {
        let host = KeyPair::generate().unwrap();
        let device = KeyPair::generate().unwrap();
        let original_context = context();
        let mut old_peer =
            SecureChannel::new_peer(&device, &host.public_key_hex(), &original_context).unwrap();
        let frame = old_peer.seal(b"old stop command").unwrap();
        for change in 0..3 {
            let mut new_context = original_context.clone();
            match change {
                0 => new_context.host_nonce = random_secret().unwrap(),
                1 => new_context.peer_nonce = random_secret().unwrap(),
                _ => new_context.connection_id = random_secret().unwrap(),
            }
            let mut new_host =
                SecureChannel::new_host(&host, &device.public_key_hex(), &new_context).unwrap();
            assert_eq!(
                new_host.open(&frame).unwrap_err(),
                CryptoError::Authentication
            );
        }
    }

    #[test]
    fn wrong_host_or_device_cannot_decrypt_a_channel() {
        let host = KeyPair::generate().unwrap();
        let device = KeyPair::generate().unwrap();
        let intruder = KeyPair::generate().unwrap();
        let context = context();
        let mut peer = SecureChannel::new_peer(&device, &host.public_key_hex(), &context).unwrap();
        let frame = peer.seal(b"secret").unwrap();
        let mut wrong_host =
            SecureChannel::new_host(&intruder, &device.public_key_hex(), &context).unwrap();
        assert_eq!(
            wrong_host.open(&frame).unwrap_err(),
            CryptoError::Authentication
        );
        let mut wrong_peer_binding =
            SecureChannel::new_host(&host, &intruder.public_key_hex(), &context).unwrap();
        assert_eq!(
            wrong_peer_binding.open(&frame).unwrap_err(),
            CryptoError::Authentication
        );
    }

    #[test]
    fn registration_requires_host_secret_and_fresh_relay_challenge() {
        let host = KeyPair::generate().unwrap();
        let intruder = KeyPair::generate().unwrap();
        let challenge = HostChallenge::generate().unwrap();
        let proof = host
            .prove_host(&challenge.ephemeral_public_key, &challenge.challenge)
            .unwrap();
        assert!(challenge.verify(&host.public_key_hex(), &proof).is_ok());
        let challenge = HostChallenge::generate().unwrap();
        let impostor_proof = intruder
            .prove_host(&challenge.ephemeral_public_key, &challenge.challenge)
            .unwrap();
        assert_eq!(
            challenge
                .verify(&host.public_key_hex(), &impostor_proof)
                .unwrap_err(),
            CryptoError::Authentication
        );
        let challenge = HostChallenge::generate().unwrap();
        let wrong_challenge = host
            .prove_host(&challenge.ephemeral_public_key, &random_secret().unwrap())
            .unwrap();
        assert_eq!(
            challenge
                .verify(&host.public_key_hex(), &wrong_challenge)
                .unwrap_err(),
            CryptoError::Authentication
        );
        let challenge = HostChallenge::generate().unwrap();
        assert_eq!(
            challenge
                .verify(&host.public_key_hex(), &proof)
                .unwrap_err(),
            CryptoError::Authentication
        );
    }

    #[test]
    fn key_import_and_host_id_use_canonical_uncompressed_points() {
        let key = KeyPair::generate().unwrap();
        let restored = KeyPair::from_secret_bytes(key.secret_bytes().as_ref()).unwrap();
        assert_eq!(key.public_key_hex(), restored.public_key_hex());
        assert_eq!(
            host_id(&key.public_key_hex()).unwrap(),
            host_id(&key.public_key_hex().to_uppercase()).unwrap()
        );
        assert!(
            host_id(&encode_hex(
                key.secret.public_key().to_sec1_point(true).as_bytes()
            ))
            .is_err()
        );
        assert!(KeyPair::from_secret_bytes(&[0; 32]).is_err());
        assert!(KeyPair::from_secret_bytes(&[1; 31]).is_err());
        assert!(host_id(&"ff".repeat(65)).is_err());
    }

    #[test]
    fn bounded_frames_and_sequence_exhaustion_require_reconnect() {
        let (mut host, mut peer) = pair();
        assert_eq!(
            peer.seal(&vec![0; PLAINTEXT_MAX_BYTES + 1]).unwrap_err(),
            CryptoError::TooLarge
        );
        let mut frame = peer.seal(b"small").unwrap();
        frame.nonce = "A".repeat(100);
        assert_eq!(host.open(&frame).unwrap_err(), CryptoError::TooLarge);
        peer.send_seq = MAX_CHANNEL_FRAMES;
        assert_eq!(peer.seal(b"small").unwrap_err(), CryptoError::Exhausted);
        host.receive_seq = MAX_CHANNEL_FRAMES;
        assert_eq!(host.open(&frame).unwrap_err(), CryptoError::Exhausted);
    }

    #[test]
    fn browser_webcrypto_fixture_matches_keys_proof_and_both_frame_directions() {
        let fixture: serde_json::Value =
            serde_json::from_str(include_str!("../tests/webcrypto-v1.json")).unwrap();
        let text = |name: &str| fixture[name].as_str().unwrap();
        let host =
            KeyPair::from_secret_bytes(&decode_hex(text("host_secret"), 32).unwrap()).unwrap();
        let peer =
            KeyPair::from_secret_bytes(&decode_hex(text("peer_secret"), 32).unwrap()).unwrap();
        let context: ChannelContext = serde_json::from_value(fixture["context"].clone()).unwrap();
        assert_eq!(host.public_key_hex(), text("host_public_key"));
        assert_eq!(host_id(&host.public_key_hex()).unwrap(), text("host_id"));
        assert_eq!(
            host.prove_host(text("ephemeral_public_key"), text("challenge"))
                .unwrap(),
            text("proof")
        );
        let mut host_channel =
            SecureChannel::new_host(&host, &peer.public_key_hex(), &context).unwrap();
        let mut peer_channel =
            SecureChannel::new_peer(&peer, &host.public_key_hex(), &context).unwrap();
        assert_eq!(
            encode_hex(host_channel.send_key.as_ref()),
            text("host_to_peer_key")
        );
        assert_eq!(
            encode_hex(peer_channel.send_key.as_ref()),
            text("peer_to_host_key")
        );
        let host_frame: SealedFrame =
            serde_json::from_value(fixture["host_frame"].clone()).unwrap();
        let peer_frame: SealedFrame =
            serde_json::from_value(fixture["peer_frame"].clone()).unwrap();
        assert_eq!(
            peer_channel.open(&host_frame).unwrap().as_slice(),
            text("plaintext").as_bytes()
        );
        assert_eq!(
            host_channel.open(&peer_frame).unwrap().as_slice(),
            text("plaintext").as_bytes()
        );
    }
}
