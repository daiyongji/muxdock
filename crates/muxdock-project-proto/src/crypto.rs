//! P-256 ECDH, HKDF-SHA256 and AES-256-GCM with browser Web Crypto encodings.
//!
//! Every connection includes fresh nonces from BOTH endpoints, in addition to
//! the relay routing ID. A malicious relay cannot restore an old channel by
//! replaying its connection ID. The invite pins the Host's static public key;
//! the Host binds the authenticated device key to project capabilities.
//!
//! When both endpoint nonces carry [`HYBRID_NONCE_TAG`], the first frame in
//! each direction upgrades the channel (ADR-0271): the Host offers ephemeral
//! P-256 and ML-KEM-768 keys, the peer answers with its ephemeral P-256 key
//! and an ML-KEM ciphertext, and both switch to keys derived from the static
//! ECDH, ephemeral ECDH and ML-KEM secrets together. Recorded traffic then
//! stays confidential against a future quantum computer, and a later identity
//! key compromise no longer exposes it.

use aes_gcm::{
    Aes256Gcm,
    aead::{Aead, KeyInit, Payload, array::Array},
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use hkdf::{
    Hkdf,
    hmac::{Hmac, Mac},
};
use ml_kem::{
    B32, DecapsulationKey768, EncapsulationKey768, Key, Seed,
    kem::{Decapsulate, KeyExport},
    ml_kem_768::Ciphertext as KemCiphertext,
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
const HYBRID_DOMAIN: &[u8] = b"muxdock-project/hybrid/v1\0";
/// Leading bytes of an endpoint nonce whose sender performs the hybrid upgrade.
///
/// Nonces are part of the channel binding, so a relay that strips the tag
/// changes the keys and the channel fails closed.
pub const HYBRID_NONCE_TAG: [u8; 16] = *b"mxpq-mlkem768-v1";
const ENCAPSULATION_KEY_BYTES: usize = 1184;
const KEM_CIPHERTEXT_BYTES: usize = 1088;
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
    Handshake,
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
            Self::Handshake => "unexpected or malformed post-quantum upgrade",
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

impl ChannelContext {
    /// Both endpoints advertised the hybrid post-quantum upgrade.
    #[must_use]
    pub fn hybrid(&self) -> bool {
        offers_hybrid(&self.peer_nonce) && offers_hybrid(&self.host_nonce)
    }
}

/// A fresh endpoint nonce that advertises the hybrid upgrade: the 16-byte
/// [`HYBRID_NONCE_TAG`] followed by 128 random bits, as 64 hex characters.
/// # Errors
/// Returns an error if OS randomness is unavailable.
pub fn hybrid_nonce() -> Result<String, CryptoError> {
    let mut bytes = [0_u8; 32];
    bytes[..16].copy_from_slice(&HYBRID_NONCE_TAG);
    getrandom::fill(&mut bytes[16..]).map_err(|_| CryptoError::Random)?;
    Ok(encode_hex(&bytes))
}

/// Whether an endpoint nonce advertises the hybrid upgrade.
#[must_use]
pub fn offers_hybrid(nonce: &str) -> bool {
    decode_hex(nonce, 32).is_ok_and(|bytes| bytes[..16] == HYBRID_NONCE_TAG)
}

/// The Host's first frame on a hybrid channel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HybridOffer {
    /// Ephemeral P-256 key, uncompressed SEC1 as 130 hex characters.
    pub ephemeral_public_key: String,
    /// ML-KEM-768 encapsulation key, standard base64 of 1184 bytes.
    pub encapsulation_key: String,
}

/// The peer's first frame on a hybrid channel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HybridAnswer {
    /// Ephemeral P-256 key, uncompressed SEC1 as 130 hex characters.
    pub ephemeral_public_key: String,
    /// ML-KEM-768 ciphertext, standard base64 of 1088 bytes.
    pub ciphertext: String,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum HybridMessage {
    HybridOffer(HybridOffer),
    HybridAnswer(HybridAnswer),
}

/// The Host's ephemeral secrets for one hybrid upgrade. Never serialized or
/// reused: each connection generates its own and drops it after the upgrade.
pub struct HybridHostSecret {
    ephemeral: KeyPair,
    kem: DecapsulationKey768,
    offer: HybridOffer,
}

impl HybridHostSecret {
    /// Generate fresh ephemeral P-256 and ML-KEM-768 keys.
    /// # Errors
    /// Returns an error if OS randomness is unavailable.
    pub fn generate() -> Result<Self, CryptoError> {
        let ephemeral = KeyPair::generate()?;
        let mut seed = Zeroizing::new([0_u8; 64]);
        getrandom::fill(seed.as_mut()).map_err(|_| CryptoError::Random)?;
        Ok(Self::from_parts(ephemeral, &seed))
    }

    fn from_parts(ephemeral: KeyPair, seed: &[u8; 64]) -> Self {
        let kem = DecapsulationKey768::from_seed(Seed::from(*seed));
        let offer = HybridOffer {
            ephemeral_public_key: ephemeral.public_key_hex(),
            encapsulation_key: STANDARD.encode(kem.encapsulation_key().to_bytes()),
        };
        Self {
            ephemeral,
            kem,
            offer,
        }
    }

    #[must_use]
    pub const fn offer(&self) -> &HybridOffer {
        &self.offer
    }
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
    /// Static ECDH secret, kept until a hybrid upgrade mixes it into new keys.
    static_shared: Option<Zeroizing<[u8; 32]>>,
    hybrid: bool,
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
        let mut static_shared = Zeroizing::new([0_u8; 32]);
        static_shared.copy_from_slice(shared.raw_secret_bytes().as_ref());
        Ok(Self {
            send_key,
            receive_key,
            context: binding,
            side,
            send_seq: 0,
            receive_seq: 0,
            static_shared: Some(static_shared),
            hybrid: false,
        })
    }

    /// Whether this channel completed the hybrid post-quantum upgrade.
    #[must_use]
    pub const fn is_hybrid(&self) -> bool {
        self.hybrid
    }

    /// Host: seal the offer as the first Host frame of a hybrid channel.
    /// # Errors
    /// Rejects a Peer channel, a channel that already sent or received a
    /// frame, or OS random failures.
    pub fn seal_hybrid_offer(
        &mut self,
        secret: &HybridHostSecret,
    ) -> Result<SealedFrame, CryptoError> {
        if self.side != ChannelSide::Host
            || self.hybrid
            || self.send_seq != 0
            || self.receive_seq != 0
        {
            return Err(CryptoError::Handshake);
        }
        let message = serde_json::to_vec(&HybridMessage::HybridOffer(secret.offer.clone()))
            .map_err(|_| CryptoError::InvalidEncoding)?;
        self.seal(&message)
    }

    /// Host: open the peer's first frame as its answer to the sealed offer and
    /// switch both directions to the hybrid keys.
    /// # Errors
    /// Rejects anything but the expected answer, which leaves the channel
    /// unusable; the caller must drop the connection.
    pub fn finish_hybrid(
        &mut self,
        secret: &HybridHostSecret,
        frame: &SealedFrame,
    ) -> Result<(), CryptoError> {
        if self.side != ChannelSide::Host
            || self.hybrid
            || self.send_seq != 1
            || self.receive_seq != 0
        {
            return Err(CryptoError::Handshake);
        }
        let plaintext = self.open(frame)?;
        let Ok(HybridMessage::HybridAnswer(answer)) = serde_json::from_slice(&plaintext) else {
            return Err(CryptoError::Handshake);
        };
        let peer_ephemeral_bytes = decode_hex(&answer.ephemeral_public_key, 65)?;
        let peer_ephemeral = parse_public_key(&answer.ephemeral_public_key)?;
        let ciphertext = decode_exact_base64(&answer.ciphertext, KEM_CIPHERTEXT_BYTES)?;
        let kem_ciphertext = KemCiphertext::try_from(ciphertext.as_slice())
            .map_err(|_| CryptoError::InvalidEncoding)?;
        let kem_shared = secret.kem.decapsulate(&kem_ciphertext);
        let ephemeral_shared = diffie_hellman(
            secret.ephemeral.secret.to_nonzero_scalar(),
            peer_ephemeral.as_affine(),
        );
        let transcript = self.hybrid_transcript(
            &decode_hex(&secret.offer.ephemeral_public_key, 65)?,
            &decode_exact_base64(&secret.offer.encapsulation_key, ENCAPSULATION_KEY_BYTES)?,
            &peer_ephemeral_bytes,
            &ciphertext,
        );
        self.switch_to_hybrid(
            &transcript,
            ephemeral_shared.raw_secret_bytes().as_ref(),
            kem_shared.as_ref(),
        )
    }

    /// Peer: open the Host's first frame as its hybrid offer, seal the answer
    /// as the first peer frame, and switch both directions to the hybrid
    /// keys. Send the returned frame before any request.
    /// # Errors
    /// Rejects anything but the expected offer, which leaves the channel
    /// unusable; the caller must drop the connection.
    pub fn accept_hybrid_offer(&mut self, frame: &SealedFrame) -> Result<SealedFrame, CryptoError> {
        let ephemeral = KeyPair::generate()?;
        let mut message = Zeroizing::new([0_u8; 32]);
        getrandom::fill(message.as_mut()).map_err(|_| CryptoError::Random)?;
        self.accept_hybrid_offer_with(frame, &ephemeral, &message)
    }

    fn accept_hybrid_offer_with(
        &mut self,
        frame: &SealedFrame,
        ephemeral: &KeyPair,
        message: &[u8; 32],
    ) -> Result<SealedFrame, CryptoError> {
        if self.side != ChannelSide::Peer
            || self.hybrid
            || self.send_seq != 0
            || self.receive_seq != 0
        {
            return Err(CryptoError::Handshake);
        }
        let plaintext = self.open(frame)?;
        let Ok(HybridMessage::HybridOffer(offer)) = serde_json::from_slice(&plaintext) else {
            return Err(CryptoError::Handshake);
        };
        let host_ephemeral_bytes = decode_hex(&offer.ephemeral_public_key, 65)?;
        let host_ephemeral = parse_public_key(&offer.ephemeral_public_key)?;
        let encapsulation_key =
            decode_exact_base64(&offer.encapsulation_key, ENCAPSULATION_KEY_BYTES)?;
        let key = Key::<EncapsulationKey768>::try_from(encapsulation_key.as_slice())
            .map_err(|_| CryptoError::InvalidKey)?;
        let key = EncapsulationKey768::new(&key).map_err(|_| CryptoError::InvalidKey)?;
        let (kem_ciphertext, kem_shared) = key.encapsulate_deterministic(&B32::from(*message));
        let ephemeral_shared = diffie_hellman(
            ephemeral.secret.to_nonzero_scalar(),
            host_ephemeral.as_affine(),
        );
        let answer = HybridAnswer {
            ephemeral_public_key: ephemeral.public_key_hex(),
            ciphertext: STANDARD.encode(kem_ciphertext.as_slice()),
        };
        let sealed = self.seal(
            &serde_json::to_vec(&HybridMessage::HybridAnswer(answer))
                .map_err(|_| CryptoError::InvalidEncoding)?,
        )?;
        let transcript = self.hybrid_transcript(
            &host_ephemeral_bytes,
            &encapsulation_key,
            &decode_hex(&ephemeral.public_key_hex(), 65)?,
            kem_ciphertext.as_slice(),
        );
        self.switch_to_hybrid(
            &transcript,
            ephemeral_shared.raw_secret_bytes().as_ref(),
            kem_shared.as_ref(),
        )?;
        Ok(sealed)
    }

    /// Domain, the v1 binding, then both ephemeral P-256 keys and the ML-KEM
    /// key and ciphertext in offer/answer order. Every part has a fixed length.
    fn hybrid_transcript(
        &self,
        host_ephemeral: &[u8],
        encapsulation_key: &[u8],
        peer_ephemeral: &[u8],
        ciphertext: &[u8],
    ) -> Vec<u8> {
        let mut transcript = HYBRID_DOMAIN.to_vec();
        transcript.extend_from_slice(&self.context);
        transcript.extend_from_slice(host_ephemeral);
        transcript.extend_from_slice(encapsulation_key);
        transcript.extend_from_slice(peer_ephemeral);
        transcript.extend_from_slice(ciphertext);
        transcript
    }

    fn switch_to_hybrid(
        &mut self,
        transcript: &[u8],
        ephemeral_shared: &[u8],
        kem_shared: &[u8],
    ) -> Result<(), CryptoError> {
        let static_shared = self.static_shared.take().ok_or(CryptoError::Handshake)?;
        let mut ikm = Zeroizing::new([0_u8; 96]);
        ikm[..32].copy_from_slice(static_shared.as_ref());
        ikm[32..64].copy_from_slice(ephemeral_shared);
        ikm[64..].copy_from_slice(kem_shared);
        let host_key = derive_key(ikm.as_ref(), transcript, HOST_DIRECTION)?;
        let peer_key = derive_key(ikm.as_ref(), transcript, PEER_DIRECTION)?;
        let (send_key, receive_key) = match self.side {
            ChannelSide::Host => (host_key, peer_key),
            ChannelSide::Peer => (peer_key, host_key),
        };
        let mut context = HYBRID_DOMAIN.to_vec();
        context.extend_from_slice(&Sha256::digest(transcript));
        self.send_key = send_key;
        self.receive_key = receive_key;
        self.context = context;
        self.send_seq = 0;
        self.receive_seq = 0;
        self.hybrid = true;
        Ok(())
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
        self.seal_with_nonce(plaintext, nonce)
    }

    fn seal_with_nonce(
        &mut self,
        plaintext: &[u8],
        nonce: [u8; 12],
    ) -> Result<SealedFrame, CryptoError> {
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

fn decode_exact_base64(text: &str, length: usize) -> Result<Vec<u8>, CryptoError> {
    let decoded = decode_base64(text, length)?;
    if decoded.len() == length {
        Ok(decoded)
    } else {
        Err(CryptoError::InvalidEncoding)
    }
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

    fn hybrid_context() -> ChannelContext {
        ChannelContext {
            connection_id: random_secret().unwrap(),
            peer_nonce: hybrid_nonce().unwrap(),
            host_nonce: hybrid_nonce().unwrap(),
        }
    }

    /// Host and peer channels on a hybrid context, upgraded through real frames.
    fn hybrid_pair() -> (SecureChannel, SecureChannel) {
        let host = KeyPair::generate().unwrap();
        let peer = KeyPair::generate().unwrap();
        let context = hybrid_context();
        let mut host_channel =
            SecureChannel::new_host(&host, &peer.public_key_hex(), &context).unwrap();
        let mut peer_channel =
            SecureChannel::new_peer(&peer, &host.public_key_hex(), &context).unwrap();
        let secret = HybridHostSecret::generate().unwrap();
        let offer = host_channel.seal_hybrid_offer(&secret).unwrap();
        let answer = peer_channel.accept_hybrid_offer(&offer).unwrap();
        host_channel.finish_hybrid(&secret, &answer).unwrap();
        (host_channel, peer_channel)
    }

    #[test]
    fn hybrid_nonce_carries_the_tag_and_random_nonces_do_not() {
        let nonce = hybrid_nonce().unwrap();
        assert!(offers_hybrid(&nonce));
        assert_ne!(nonce, hybrid_nonce().unwrap());
        assert!(!offers_hybrid(&random_secret().unwrap()));
        assert!(!offers_hybrid("not hex"));
        assert!(hybrid_context().hybrid());
        assert!(!context().hybrid());
        let mut one_sided = hybrid_context();
        one_sided.host_nonce = random_secret().unwrap();
        assert!(!one_sided.hybrid());
    }

    #[test]
    fn hybrid_upgrade_switches_both_directions_to_fresh_keys() {
        let host = KeyPair::generate().unwrap();
        let peer = KeyPair::generate().unwrap();
        let context = hybrid_context();
        let mut host_channel =
            SecureChannel::new_host(&host, &peer.public_key_hex(), &context).unwrap();
        let mut peer_channel =
            SecureChannel::new_peer(&peer, &host.public_key_hex(), &context).unwrap();
        let classical_send = *host_channel.send_key;
        let secret = HybridHostSecret::generate().unwrap();
        let offer = host_channel.seal_hybrid_offer(&secret).unwrap();
        let answer = peer_channel.accept_hybrid_offer(&offer).unwrap();
        host_channel.finish_hybrid(&secret, &answer).unwrap();
        assert!(host_channel.is_hybrid() && peer_channel.is_hybrid());
        assert_ne!(*host_channel.send_key, classical_send);
        assert_eq!(*host_channel.send_key, *peer_channel.receive_key);
        assert_eq!(*peer_channel.send_key, *host_channel.receive_key);
        assert!(host_channel.static_shared.is_none() && peer_channel.static_shared.is_none());

        let request = peer_channel.seal(b"join project").unwrap();
        assert_eq!(request.seq, 0);
        assert_eq!(
            host_channel.open(&request).unwrap().as_slice(),
            b"join project"
        );
        let response = host_channel.seal(b"joined").unwrap();
        assert_eq!(peer_channel.open(&response).unwrap().as_slice(), b"joined");
        // A frame under the classical keys no longer authenticates.
        let mut classical =
            SecureChannel::new_peer(&peer, &host.public_key_hex(), &context).unwrap();
        let mut stale = classical.seal(b"join project").unwrap();
        stale.seq = host_channel.receive_seq;
        assert_eq!(
            host_channel.open(&stale).unwrap_err(),
            CryptoError::Authentication
        );
    }

    #[test]
    fn hybrid_upgrade_rejects_wrong_order_tampering_and_repeats() {
        let host = KeyPair::generate().unwrap();
        let peer = KeyPair::generate().unwrap();
        let context = hybrid_context();
        let new_pair = || {
            (
                SecureChannel::new_host(&host, &peer.public_key_hex(), &context).unwrap(),
                SecureChannel::new_peer(&peer, &host.public_key_hex(), &context).unwrap(),
            )
        };
        let secret = HybridHostSecret::generate().unwrap();

        // Only the Host offers, only first; the Host finishes only after offering.
        let (mut host_channel, mut peer_channel) = new_pair();
        assert_eq!(
            peer_channel.seal_hybrid_offer(&secret).unwrap_err(),
            CryptoError::Handshake
        );
        let request = peer_channel.seal(b"request").unwrap();
        assert_eq!(
            host_channel.finish_hybrid(&secret, &request).unwrap_err(),
            CryptoError::Handshake
        );

        // A request in place of the answer, or an event in place of the offer.
        let (mut host_channel, mut peer_channel) = new_pair();
        let offer = host_channel.seal_hybrid_offer(&secret).unwrap();
        let not_an_answer = peer_channel
            .seal(br#"{"id":"1","command":{"type":"list_projects"}}"#)
            .unwrap();
        assert_eq!(
            host_channel
                .finish_hybrid(&secret, &not_an_answer)
                .unwrap_err(),
            CryptoError::Handshake
        );
        let (mut host_channel, mut peer_channel_b) = new_pair();
        let event = host_channel
            .seal(br#"{"type":"event","event":{}}"#)
            .unwrap();
        assert_eq!(
            peer_channel_b.accept_hybrid_offer(&event).unwrap_err(),
            CryptoError::Handshake
        );

        // A tampered answer fails authentication and never upgrades.
        let (mut host_channel, mut peer_channel) = new_pair();
        let offer_b = host_channel.seal_hybrid_offer(&secret).unwrap();
        let mut answer = peer_channel.accept_hybrid_offer(&offer_b).unwrap();
        let mut bytes = STANDARD.decode(&answer.ciphertext).unwrap();
        bytes[40] ^= 1;
        answer.ciphertext = STANDARD.encode(bytes);
        assert_eq!(
            host_channel.finish_hybrid(&secret, &answer).unwrap_err(),
            CryptoError::Authentication
        );
        assert!(!host_channel.is_hybrid());

        // The offer is accepted once.
        let (_, mut peer_channel) = new_pair();
        peer_channel.accept_hybrid_offer(&offer).unwrap();
        assert_eq!(
            peer_channel.accept_hybrid_offer(&offer).unwrap_err(),
            CryptoError::Handshake
        );
    }

    #[test]
    fn hybrid_offer_from_a_host_without_the_static_key_fails() {
        let host = KeyPair::generate().unwrap();
        let intruder = KeyPair::generate().unwrap();
        let peer = KeyPair::generate().unwrap();
        let context = hybrid_context();
        let mut fake_host =
            SecureChannel::new_host(&intruder, &peer.public_key_hex(), &context).unwrap();
        let mut peer_channel =
            SecureChannel::new_peer(&peer, &host.public_key_hex(), &context).unwrap();
        let offer = fake_host
            .seal_hybrid_offer(&HybridHostSecret::generate().unwrap())
            .unwrap();
        assert_eq!(
            peer_channel.accept_hybrid_offer(&offer).unwrap_err(),
            CryptoError::Authentication
        );
    }

    #[test]
    fn stripping_the_hybrid_tag_breaks_the_channel_instead_of_downgrading_it() {
        let host = KeyPair::generate().unwrap();
        let peer = KeyPair::generate().unwrap();
        let context = hybrid_context();
        let mut stripped = context.clone();
        stripped.host_nonce = format!("{}{}", "00".repeat(16), &context.host_nonce[32..]);
        assert!(!stripped.hybrid());
        let mut host_channel =
            SecureChannel::new_host(&host, &peer.public_key_hex(), &context).unwrap();
        let mut peer_channel =
            SecureChannel::new_peer(&peer, &host.public_key_hex(), &stripped).unwrap();
        let classical_request = peer_channel.seal(b"request").unwrap();
        assert_eq!(
            host_channel.open(&classical_request).unwrap_err(),
            CryptoError::Authentication
        );
    }

    #[test]
    fn hybrid_channels_keep_replay_and_reflection_protection() {
        let (mut host, mut peer) = hybrid_pair();
        let request = peer.seal(b"create session").unwrap();
        assert!(peer.open(&request).is_err());
        assert_eq!(host.open(&request).unwrap().as_slice(), b"create session");
        assert_eq!(host.open(&request).unwrap_err(), CryptoError::Replay);
    }

    fn fixture_key(byte: u8) -> KeyPair {
        let mut secret = [0_u8; 32];
        secret[31] = byte;
        KeyPair::from_secret_bytes(&secret).unwrap()
    }

    /// Deterministic TEST DATA ONLY: Rust is the reference the browser
    /// module (`web/tests/hybrid.test.mjs`) must reproduce.
    fn hybrid_fixture() -> serde_json::Value {
        let mlkem: Vec<_> = (0_u8..4)
            .map(|case| {
                let seed: [u8; 64] = std::array::from_fn(|index| {
                    u8::try_from(index).unwrap().wrapping_mul(29) ^ case.wrapping_mul(0x5b)
                });
                let message: [u8; 32] = std::array::from_fn(|index| {
                    u8::try_from(index)
                        .unwrap()
                        .wrapping_mul(7)
                        .wrapping_add(case)
                });
                let decapsulation = DecapsulationKey768::from_seed(Seed::from(seed));
                let encapsulation = decapsulation.encapsulation_key();
                let (ciphertext, shared) =
                    encapsulation.encapsulate_deterministic(&B32::from(message));
                assert_eq!(decapsulation.decapsulate(&ciphertext), shared);
                serde_json::json!({
                    "seed": encode_hex(&seed),
                    "encapsulation_key": STANDARD.encode(encapsulation.to_bytes()),
                    "message": encode_hex(&message),
                    "ciphertext": STANDARD.encode(ciphertext.as_slice()),
                    "shared_secret": encode_hex(shared.as_slice()),
                })
            })
            .collect();

        let host = fixture_key(1);
        let peer = fixture_key(2);
        let host_ephemeral = fixture_key(5);
        let peer_ephemeral = fixture_key(6);
        let tag = encode_hex(&HYBRID_NONCE_TAG);
        let context = ChannelContext {
            connection_id: "11".repeat(32),
            peer_nonce: format!("{tag}{}", "22".repeat(16)),
            host_nonce: format!("{tag}{}", "33".repeat(16)),
        };
        let kem_seed: [u8; 64] = std::array::from_fn(|index| u8::try_from(index).unwrap());
        let kem_message = [0x42_u8; 32];
        let mut host_channel =
            SecureChannel::new_host(&host, &peer.public_key_hex(), &context).unwrap();
        let mut peer_channel =
            SecureChannel::new_peer(&peer, &host.public_key_hex(), &context).unwrap();
        let mut answer_reader =
            SecureChannel::new_host(&host, &peer.public_key_hex(), &context).unwrap();
        let secret = HybridHostSecret::from_parts(fixture_key(5), &kem_seed);
        let offer_message =
            serde_json::to_vec(&HybridMessage::HybridOffer(secret.offer().clone())).unwrap();
        let offer_frame = host_channel
            .seal_with_nonce(&offer_message, [0; 12])
            .unwrap();
        let answer_frame = peer_channel
            .accept_hybrid_offer_with(&offer_frame, &peer_ephemeral, &kem_message)
            .unwrap();
        let answer: serde_json::Value =
            serde_json::from_slice(&answer_reader.open(&answer_frame).unwrap()).unwrap();
        host_channel.finish_hybrid(&secret, &answer_frame).unwrap();
        let plaintext = "MuxDock shared project 测试";
        let host_frame = host_channel
            .seal_with_nonce(plaintext.as_bytes(), [0; 12])
            .unwrap();
        let peer_frame = peer_channel
            .seal_with_nonce(plaintext.as_bytes(), [0; 12])
            .unwrap();
        serde_json::json!({
            "mlkem768": mlkem,
            "channel": {
                "host_secret": encode_hex(&host.secret_bytes()[..]),
                "peer_secret": encode_hex(&peer.secret_bytes()[..]),
                "host_ephemeral_secret": encode_hex(&host_ephemeral.secret_bytes()[..]),
                "peer_ephemeral_secret": encode_hex(&peer_ephemeral.secret_bytes()[..]),
                "host_public_key": host.public_key_hex(),
                "peer_public_key": peer.public_key_hex(),
                "peer_ephemeral_public_key": peer_ephemeral.public_key_hex(),
                "context": context,
                "kem_seed": encode_hex(&kem_seed),
                "kem_message": encode_hex(&kem_message),
                "offer": serde_json::from_slice::<serde_json::Value>(&offer_message).unwrap(),
                "answer": answer,
                "offer_frame": offer_frame,
                "binding": encode_hex(&host_channel.context),
                "host_to_peer_key": encode_hex(host_channel.send_key.as_ref()),
                "peer_to_host_key": encode_hex(peer_channel.send_key.as_ref()),
                "plaintext": plaintext,
                "host_frame": host_frame,
                "peer_frame": peer_frame,
            },
        })
    }

    #[test]
    fn hybrid_fixture_matches_the_rust_reference() {
        let checked_in: serde_json::Value =
            serde_json::from_str(include_str!("../tests/hybrid-v1.json")).unwrap();
        assert_eq!(hybrid_fixture(), checked_in);
    }

    /// `cargo test -p muxdock-project-proto write_hybrid_fixture -- --ignored`
    /// deliberately regenerates the checked-in fixture.
    #[test]
    #[ignore = "writes tests/hybrid-v1.json"]
    fn write_hybrid_fixture() {
        let text = serde_json::to_string_pretty(&hybrid_fixture()).unwrap() + "\n";
        std::fs::write(
            concat!(env!("CARGO_MANIFEST_DIR"), "/tests/hybrid-v1.json"),
            text,
        )
        .unwrap();
    }
}
